// The modeset and SDL2 playground packages on kandelo-gl (Rust GPU slice 6
// Task 2a, rulings H1 and H2), on a Node kgpu display machine whose GPU
// worker renders with the WebGL 2 test double, as an embedder's factory
// supplies one (host/test/kgpu-host.test.ts).
//
// The machine is built the way the app builds one: the ordinary package
// output at its guest path, the package's grouped output where the shell
// composer installs it (sharedMemoryProgramPath(sha256(ordinary))), and
// the launch by path with executionBackend "memory-group". The programs
// are the packages' own outputs, never converted in the test, so a recipe
// that did not move a program to kandelo-gl fails here.
//
// What Node cannot show: frames. The double has no canvas, so the GPU
// worker's presenter draws nothing and relays no frame to the display
// port (webgl2-backend.ts `present`), and the presenter's stats slots
// (frames, size, presenter id) stay 0; the double also rasterizes only
// trivial programs. Nor does NodeKernelHost expose the device's pinned
// frames; kgpu-host.test.ts pins those on the kernel worker directly.
// What Node does show: the program's EGL display, context and window on
// kandelo-gl, its swaps, and its KMS commits completed at the GPU
// worker's vblanks. The browser specs show the frames (slice 6 Task 4).
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { MessageChannel, type MessagePort as NodeMessagePort } from 'node:worker_threads';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary } from '../src/binary-resolver';
import { NodeKernelHost } from '../src/node-kernel-host';
import { sharedMemoryProgramPath } from '../src/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../src/vfs/zip';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';
import { resolvePackagePrefix } from './package-prefix';

const root = resolve(import.meta.dirname, '../..');
const SIGTERM = 15;
const EV_SYN = 0, EV_KEY = 1, SYN_REPORT = 0, KEY_ESC = 1;
/** The kernel's stats slots, written at each vblank (kernel-worker.ts
 * `#afterDisplayVblank`): KMS commits and whether the CRTC scans out. */
const COMMITS = 5, SCANNING = 9;

let directory: string, rootfsImage: Uint8Array;
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

/** A package's ordinary output and its grouped output (the `-shared.zip`
 * the resolver derives with the SDK translator, holding `program.wasm`). */
function packageProgram(ordinaryPath: string, sharedPath: string): { ordinary: Uint8Array; grouped: Uint8Array } {
  const ordinary = new Uint8Array(readFileSync(resolveBinary(ordinaryPath)));
  const archive = new Uint8Array(readFileSync(resolveBinary(sharedPath)));
  const entries = parseZipCentralDirectory(archive);
  expect(entries.map(entry => entry.fileName)).toEqual(['program.wasm']);
  return { ordinary, grouped: extractZipEntry(archive, entries[0]!) };
}

beforeAll(async () => {
  assertFreshGpuExecutor(root);
  mkdirSync(join(root, '.scratch'), { recursive: true });
  directory = mkdtempSync(join(root, '.scratch/kgpu-demos-'));
  const fs = KandeloImageFs.create();
  try {
    for (const path of ['/tmp', '/usr', '/usr/bin']) fs.mkdir(path, path === '/tmp' ? 0o1777 : 0o755);
    for (const [guest, ordinaryPath, sharedPath] of [
      ['/usr/bin/modeset', 'programs/modeset/modeset.wasm', 'programs/modeset/modeset-shared.zip'],
      ['/usr/bin/sdl2', 'programs/sdl2-demo/sdl2.wasm', 'programs/sdl2-demo/sdl2-shared.zip'],
      ['/usr/bin/love', 'programs/love/love.wasm', 'programs/love/love-shared.zip'],
      ['/usr/bin/ffplay', 'programs/ffmpeg/ffplay.wasm', 'programs/ffmpeg/ffplay-shared.zip'],
    ] as const) {
      const { ordinary, grouped } = packageProgram(ordinaryPath, sharedPath);
      fs.writeFile(guest, ordinary, 0o755);
      const variant = sharedMemoryProgramPath(sha256(ordinary));
      ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf('/')));
      fs.writeFile(variant, grouped, 0o755);
    }
    // SDL opens libudev.so.1 to find its input devices (the sdl2 package's
    // runtime_libraries): libudev-zero's side module where the composer
    // installs it, and its grouped variant at the library's content address
    // (images/vfs/scripts/runtime-side-modules.ts).
    const udev = join(resolvePackagePrefix('libudev-zero'), 'lib');
    const library = new Uint8Array(readFileSync(join(udev, 'libudev.so')));
    ensureDirRecursive(fs, '/usr/lib');
    fs.writeFile('/usr/lib/libudev.so.1', library, 0o755);
    const udevVariant = sharedMemoryProgramPath(sha256(library));
    ensureDirRecursive(fs, udevVariant.slice(0, udevVariant.lastIndexOf('/')));
    fs.writeFile(udevVariant, new Uint8Array(readFileSync(join(udev, 'libudev-shared.wasm'))), 0o755);
    // A LÖVE game that names its third drawn frame and each key it reads,
    // and quits on Escape (slice 7 Task 7).
    ensureDirRecursive(fs, '/usr/share/love-keygame');
    fs.writeFile('/usr/share/love-keygame/main.lua', new TextEncoder().encode([
      'local drawn = 0',
      'function love.draw()',
      '  love.graphics.clear(0.2, 0.4, 0.8)',
      '  love.graphics.rectangle("fill", 10, 10, 50, 50)',
      '  drawn = drawn + 1',
      '  if drawn == 3 then print("LOVE_KEYGAME_DRAWN"); io.stdout:flush() end',
      'end',
      'function love.keypressed(k)',
      '  print("LOVE_KEYGAME_KEY " .. k); io.stdout:flush()',
      '  if k == "escape" then love.event.quit(0) end',
      'end',
      '',
    ].join('\n')), 0o644);
    rootfsImage = await fs.saveImage();
  } finally { fs.reset(); }
}, 300_000);
afterAll(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

interface Machine {
  host: NodeKernelHost;
  stats: Int32Array;
  stdout: () => string;
  stderr: () => string;
  diagnostics: string[];
  /** Frames the presenter relayed to the display port (display machines). */
  sinkFrames: number[];
  /** Settles when the display port's far end closes. */
  sinkClosed: Promise<void> | null;
}

/** A Node machine with a memory group and the WebGL 2 double; `display`
 * makes it a kgpu display machine whose presenter relays to a port this
 * test acknowledges, as `attachKgpuDisplaySink` does. */
async function machine(display: boolean, options: { kernelMaxPages?: number } = { kernelMaxPages: 1024 }, trace?: string): Promise<Machine> {
  let stdout = '', stderr = '';
  const diagnostics: string[] = [], sinkFrames: number[] = [];
  let port: NodeMessagePort | undefined, sinkClosed: Promise<void> | null = null;
  if (display) {
    const channel = new MessageChannel();
    port = channel.port1;
    sinkClosed = new Promise(resolve => channel.port2.once('close', () => resolve()));
    channel.port2.on('message', (m: { sequence: number }) => {
      sinkFrames.push(m.sequence);
      channel.port2.postMessage({ type: 'frame-ack', sequence: m.sequence });
    });
    channel.port2.unref();
  }
  const host = new NodeKernelHost({
    rootfsImage, maxPages: 16384, ...options,
    experimentalMemoryGroup: { maximumPages: 16384 },
    kgpuWebGL2Factory: new URL(`./support/kgpu-webgl2-double.ts${trace ? `?trace=${trace}` : ''}`, import.meta.url).href,
    ...(display ? { kgpuDisplay: { port: port as unknown as MessagePort } } : {}),
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: event => diagnostics.push(event.message),
  });
  await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
  const sab = new SharedArrayBuffer(64);
  host.kmsSetDisplaySize(1, 640, 480);
  host.kmsAttachStats(1, sab);
  return { host, stats: new Int32Array(sab), stdout: () => stdout, stderr: () => stderr, diagnostics, sinkFrames, sinkClosed };
}

const sleep = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));
/** Waits for `ready()`, failing with `detail()` at the deadline. */
async function until(ready: () => boolean, ms: number, detail: () => string): Promise<void> {
  for (const deadline = Date.now() + ms; !ready();) {
    if (Date.now() > deadline) throw Error(`timed out: ${detail()}`);
    await sleep(20);
  }
}
const within = <T>(promise: Promise<T>, ms: number, what: string) => Promise.race([promise,
  sleep(ms).then((): never => { throw Error(`${what} did not happen within ${ms} ms`); })]);

describe('modeset and the SDL2 playground on kandelo-gl (slice 6 Task 2a)', () => {
  it('modeset_presents_on_kgpu_display', async () => {
    const m = await machine(true);
    try {
      const { pid, exit } = await m.host.spawnFromVfs('/usr/bin/modeset', ['modeset'], { executionBackend: 'memory-group' });
      const detail = () => JSON.stringify({ stats: [...m.stats], frames: m.sinkFrames.length, stderr: m.stderr(), diagnostics: m.diagnostics });
      // A group member: the launch is the grouped output, not a fallback.
      expect((await m.host.getMemoryGroupUsage())?.admission.processes, detail()).toBe(1);
      // 30 KMS commits: a modeset, then page flips, each a frame
      // kandelo-gl rendered into the GBM surface's kgpu BO, and each flip
      // completed at a GPU worker vblank (the program waits for its event
      // before the next frame).
      await until(() => Atomics.load(m.stats, COMMITS) >= 30, 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(m.stderr()).toContain('fluid: simulation ready');
      expect(m.stderr()).toContain('fluid: modesetting rendered front');
      expect(await m.host.getGpuStatus()).toMatchObject({ state: 'running', workersStarted: 1, resets: 0 });
      // It runs until it is killed.
      expect(await m.host.signalProcess(pid, SIGTERM)).toBe(true);
      await within(exit, 30_000, 'modeset exit after SIGTERM');
      // Retirement follows the exit's publication: the group empties.
      await expect.poll(async () => {
        const usage = await m.host.getMemoryGroupUsage();
        return [usage?.admission.processes, usage?.admission.tasks, usage?.admission.images];
      }, { timeout: 10_000, interval: 50 }).toEqual([0, 0, 0]);
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
    }
    // Destroying the machine retires its GPU worker, which owned the
    // display port's near end.
    await within(m.sinkClosed!, 10_000, 'display port close at machine destroy');
  }, 300_000);

  it('sdl2_first_swap_and_escape', async () => {
    const m = await machine(true);
    try {
      const { exit } = await m.host.spawnFromVfs('/usr/bin/sdl2', ['sdl2'], { executionBackend: 'memory-group' });
      const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout(), stderr: m.stderr(), diagnostics: m.diagnostics });
      // SDL's KMSDRM video driver, its EGL window on kandelo-gl, and its
      // swaps: SDL commits each swapped frame to KMS (the first with a
      // modeset), so three commits are three swaps.
      await until(() => Atomics.load(m.stats, COMMITS) >= 3 && m.stdout().includes('sdl2: editor loaded'), 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(m.stderr(), detail()).not.toContain('ERROR');
      expect(await m.host.getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
      expect(m.stdout()).toContain('sdl2: SDL_Init OK (video=KMSDRM');
      // ESC on the evdev keyboard ends the playground cleanly.
      m.host.injectInputEventBatch([
        { device: 0, ev_type: EV_KEY, code: KEY_ESC, value: 1 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
      m.host.injectInputEventBatch([
        { device: 0, ev_type: EV_KEY, code: KEY_ESC, value: 0 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
      expect(await within(exit, 60_000, 'sdl2 exit after ESC'), detail()).toBe(0);
      expect(m.stdout()).toMatch(/sdl2: OK frames=\d+ elapsed=\d+ ms exit=esc/);
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
    }
  }, 300_000);

  it('ordinary_output_fails_loudly', async () => {
    // Ruling H2: the ordinary output's GL reaches only kandelo.kgpu.v2,
    // which answers a task outside a memory group -EOPNOTSUPP. EGL stays
    // uninitialized, the program says so and exits nonzero: no fallback,
    // no frame.
    const m = await machine(true);
    try {
      const { exit } = await m.host.spawnFromVfs('/usr/bin/modeset', ['modeset'], { executionBackend: 'ordinary' });
      const code = await within(exit, 60_000, 'ordinary modeset exit');
      expect(code, m.stderr()).not.toBe(0);
      // One diagnostic from the driver naming the boundary, then the
      // program's own report.
      expect(m.stderr()).toContain('kandelo-gl: eglInitialize: the GPU serves only memory-group programs, '
        + 'and this process is not one (EOPNOTSUPP); on a kgpu display computer, start it from the dock or with '
        + '`kandelo-page-terminal --display=kms COMMAND`\n');
      expect(m.stderr().match(/^kandelo-gl: /gm)).toHaveLength(1);
      expect(m.stderr()).toContain('fluid: eglInitialize failed (EGL error 0x3001)');
      expect(m.stderr()).not.toContain('fluid: simulation ready');
      expect(Atomics.load(m.stats, COMMITS)).toBe(0);
      expect(await m.host.getGpuStatus()).toMatchObject({ workersStarted: 0 });
    } finally {
      await m.host.destroy();
    }
  }, 120_000);

  it('grouped_on_old_machine_refuses_the_window', async () => {
    // Ruling H2: a group machine that is not a kgpu display machine keeps
    // the old GPU tier, so the GBM surface's frames are not kgpu BOs. The
    // driver refuses the surface at eglCreateWindowSurface
    // (EGL_BAD_NATIVE_WINDOW, observed 2026-12-01), before any frame;
    // modeset reports it and exits, and nothing is ever committed. (The
    // plan named this case for a context lost at the first frame; it
    // never gets that far.)
    const m = await machine(false);
    try {
      const { exit } = await m.host.spawnFromVfs('/usr/bin/modeset', ['modeset'], { executionBackend: 'memory-group' });
      const code = await within(exit, 120_000, 'grouped modeset exit on an old machine');
      expect(code, m.stderr()).not.toBe(0);
      expect(m.stderr()).toContain('fluid: eglCreateWindowSurface failed (EGL error 0x300b)\n');
      // The driver names the boundary in one line (slice 6 Task 4, H2).
      const driver = m.stderr().split('\n').filter(line => line.startsWith('kandelo-gl: '));
      // ENOMEM, observed 2026-12-01: libgbm finds no kgpu GPU frame for
      // the surface on an old-stack machine (Task 4 review m5 pins it).
      expect(driver, m.stderr()).toEqual(['kandelo-gl: eglCreateWindowSurface: the GBM surface has no kgpu frame '
        + '(ENOMEM): kgpu windows draw only on a kgpu display machine']);
      expect(m.stderr()).not.toContain('fluid: modesetting rendered front');
      expect(Atomics.load(m.stats, COMMITS)).toBe(0);
    } finally {
      await m.host.destroy();
    }
  }, 180_000);
});

// Task 2b Step 3, bounded: Freeciv and ScummVM are too large to drive on
// the WebGL 2 double in useful time, so each runs only until SDL's swapped
// frame is scanned out, on the worktree's partial shell image
// (`./run.sh partial shell freeciv-browser-bundle scummvm`), which
// has their wrappers, data and grouped outputs where the composer puts
// them. Launched as a profile's command is: bash, grouped, execs the
// wrapper, which execs the engine in the same group. The machine is then
// destroyed (not SIGTERMed: a wrapper's supervisor would outlive the
// signal, and destroy is how the app retires a machine).
//
// WHY gated on the partial image: it is a developer-local product, not a
// supported build output, and CI builds none, so CI never runs these
// cases. Without it each case is reported skipped with the command that
// enables it, never silently passed; an image whose manifest digest does
// not match its file fails.
const partialDir = join(root, 'local-binaries/partial');
const partial: { file: string; sha256: string; packages: string[] } | null =
  existsSync(join(partialDir, 'partial.json')) ? JSON.parse(readFileSync(join(partialDir, 'partial.json'), 'utf8')) : null;
const without = (pkg: string) => !partial?.packages.includes(pkg);
const PARTIAL_COMMAND = 'needs ./run.sh partial shell freeciv-browser-bundle scummvm (developer-local; CI does not run it)';
describe('LÖVE on kandelo-gl (slice 7 Task 7)', () => {
  it('love_first_swap_on_kgpu_display', async () => {
    const m = await machine(true);
    try {
      const { exit } = await m.host.spawnFromVfs('/usr/bin/love', ['love', '/usr/share/love-keygame'], {
        executionBackend: 'memory-group', env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp'] });
      const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout(), stderr: m.stderr(), diagnostics: m.diagnostics });
      // A group member, drawing through SDL's KMSDRM EGL window on
      // kandelo-gl: three drawn frames and their commits, scanned out.
      expect((await m.host.getMemoryGroupUsage())?.admission.processes, detail()).toBe(1);
      await until(() => Atomics.load(m.stats, COMMITS) >= 3 && m.stdout().includes('LOVE_KEYGAME_DRAWN'), 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(await m.host.getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
      expect(m.stderr(), detail()).not.toMatch(/kandelo-gl: |love: SDL2/);
      // Escape on the evdev keyboard reaches love.keypressed, which quits.
      m.host.injectInputEventBatch([
        { device: 0, ev_type: EV_KEY, code: KEY_ESC, value: 1 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
      m.host.injectInputEventBatch([
        { device: 0, ev_type: EV_KEY, code: KEY_ESC, value: 0 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
      expect(await within(exit, 60_000, 'love exit after Escape'), detail()).toBe(0);
      expect(m.stdout()).toContain('LOVE_KEYGAME_KEY escape');
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
    }
  }, 300_000);
});

describe('ffplay on kandelo-gl (slice 7 Task 8)', () => {
  it('ffplay_testsrc_frames_on_kgpu_display', async () => {
    // ffplay creates its window hidden and without SDL_WINDOW_OPENGL;
    // SDL_CreateRenderer then recreates it as an OpenGL window, which on
    // KMSDRM tears down and rebuilds the GBM and EGL surfaces, a path no
    // slice 6 demo took (Task 0 correction 7). lavfi's testsrc is rgb24,
    // which ffplay would upload as one RGBA texture; the graph converts it
    // to yuv420p, as a decoded video is, so ffplay creates an IYUV texture
    // and SDL's GLES2 renderer draws each frame from three luminance planes.
    // ffplay's grouped image (about 24 MB of code) does not bind in the
    // 64 MiB kernel heap the smaller demos run with: the kernel refuses it
    // with ENOMEM (slice 6 D6-1). The host's default heap, which the
    // Freeciv and ScummVM first-swap cases use too, takes it.
    // The double traces each texture upload (`?trace=`), so the case sees
    // the YUV planes arrive as single-channel luminance textures (Tasks
    // 6b-8 review M2): at 320x240, a full-size Y plane and quarter-size U
    // and V planes. (Without the format filter the uploads are RGBA, and
    // this check fails.)
    const traceName = `ffplay-uploads-${process.pid}`;
    const uploads: Array<{ call: string; width: number; height: number; format: number }> = [];
    const channel = new BroadcastChannel(traceName);
    channel.onmessage = (event: MessageEvent) => {
      const data = event.data as { call?: string; width: number; height: number; format: number };
      if (data.call === 'texImage2D' || data.call === 'texSubImage2D') uploads.push(data as typeof uploads[number]);
    };
    const m = await machine(true, {}, traceName);
    try {
      const { exit } = await m.host.spawnFromVfs('/usr/bin/ffplay',
        ['ffplay', '-loglevel', 'verbose', '-autoexit', '-f', 'lavfi', 'testsrc=duration=3:size=320x240:rate=10,format=yuv420p'],
        { executionBackend: 'memory-group', env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp'] });
      const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout().slice(-3000), stderr: m.stderr().slice(-3000), diagnostics: m.diagnostics });
      expect((await m.host.getMemoryGroupUsage())?.admission.processes, detail()).toBe(1);
      await until(() => Atomics.load(m.stats, COMMITS) >= 10, 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(await m.host.getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
      // SDL_CreateRenderer chose its GLES2 renderer, the one that recreates
      // the window as an OpenGL window (Task 0 correction 7).
      expect(m.stderr(), detail()).toContain('Initialized opengles2 renderer.');
      // -autoexit ends it after the three-second source.
      expect(await within(exit, 120_000, 'ffplay exit after its source ends'), detail()).toBe(0);
      expect(m.stderr(), detail()).not.toMatch(/kandelo-gl: |Couldn't load GLES2 function|Failed to create/);
      expect(m.diagnostics).toEqual([]);
      // At least ten frames of Y (320x240) and of U and V (160x120)
      // uploads, each a one-channel luminance image (GL_LUMINANCE, or
      // RED once kandelo-gl's executor gives it a sized WebGL 2 format).
      const LUMINANCE = 0x1909, RED = 0x1903;
      const planes = (width: number, height: number) => uploads.filter(upload =>
        upload.width === width && upload.height === height && (upload.format === LUMINANCE || upload.format === RED)).length;
      const seen = JSON.stringify(uploads.slice(0, 12));
      expect(planes(320, 240), seen).toBeGreaterThanOrEqual(10);
      expect(planes(160, 120), seen).toBeGreaterThanOrEqual(20);
    } finally {
      channel.close();
      await m.host.destroy();
    }
  }, 300_000);
});

// ffplay sets no SDL_EVDEV_DEVICES: SDL finds the kernel's keyboard through
// libudev (sdl2 is built with udev and opens libudev.so.1); a group member
// loads the library's grouped variant. The launchers no longer set the
// variable. The second case sets it to name only a keyboard that does not
// exist: an SDL that honoured it (SDL_evdev.c reads it only when built
// without udev) would open no keyboard and q would never arrive, so the
// keys arriving show that SDL found the device through libudev. (An
// ordinary process cannot start GL on a kgpu display, ruling H2; the
// browser ffmpeg spec covers ordinary ffplay on the shell's KMS pane.)
describe('ffplay keys through libudev (slice 7 rounds 5 and 5b)', () => {
  for (const [name, extra] of [
    ['ffplay_quits_on_q_from_evdev', []],
    ['ffplay_ignores_an_sdl_evdev_devices_list_naming_no_real_keyboard', ['SDL_EVDEV_DEVICES=2:/dev/input/event99']],
  ] as const) {
    it(name, async () => {
      const m = await machine(true, {});
      try {
        const { exit } = await m.host.spawnFromVfs('/usr/bin/ffplay',
          ['ffplay', '-loglevel', 'verbose', '-f', 'lavfi', 'testsrc=duration=60:size=320x240:rate=10,format=yuv420p'],
          { executionBackend: 'memory-group', env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp', ...extra] });
        const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout().slice(-3000), stderr: m.stderr().slice(-3000), diagnostics: m.diagnostics });
        expect((await m.host.getMemoryGroupUsage())?.admission.processes, detail()).toBe(1);
        await until(() => Atomics.load(m.stats, COMMITS) >= 10, 180_000, detail);
        const KEY_Q = 16;
        m.host.injectInputEventBatch([
          { device: 0, ev_type: EV_KEY, code: KEY_Q, value: 1 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
        m.host.injectInputEventBatch([
          { device: 0, ev_type: EV_KEY, code: KEY_Q, value: 0 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
        expect(await within(exit, 60_000, 'ffplay exit after q'), detail()).toBe(0);
      } finally {
        await m.host.destroy();
      }
    }, 300_000);
  }
});

describe('Freeciv and ScummVM to their first swap (slice 6 Task 2b; plugin ScummVM since slice 7 Task 9)', () => {
  async function firstSwap(command: string) {
    let stdout = '', stderr = '';
    const diagnostics: string[] = [];
    const host = new NodeKernelHost({
      rootfsImage: new Uint8Array(readFileSync(join(partialDir, partial!.file))), maxWorkers: 16,
      experimentalMemoryGroup: { maximumPages: 16384 },
      kgpuWebGL2Factory: new URL('./support/kgpu-webgl2-double.ts', import.meta.url).href,
      kgpuDisplay: {},
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event.message),
    });
    try {
      expect(sha256(new Uint8Array(readFileSync(join(partialDir, partial!.file)))), 'partial image digest').toBe(partial!.sha256);
      await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
      const sab = new SharedArrayBuffer(64), stats = new Int32Array(sab);
      host.kmsSetDisplaySize(1, 640, 480);
      host.kmsAttachStats(1, sab);
      // The image's ordinary account (Freeciv refuses to run as root).
      const { exit } = await host.spawnFromVfs('/bin/bash', ['bash', '-c', `exec ${command}`], {
        executionBackend: 'memory-group', uid: 1000, gid: 1000, env: ['HOME=/tmp', 'PATH=/usr/bin:/bin'],
        stdin: new Uint8Array() });
      let exited: number | null = null;
      void exit.then(code => { exited = code; }, () => { exited = -1; });
      const detail = () => JSON.stringify({ exited, stats: [...stats], stdout: stdout.slice(-4000), stderr: stderr.slice(-4000), diagnostics });
      // A frame scanned out: a probe window's teardown can commit (SDL's
      // restore SetCrtc) without scanning anything, so both are waited for.
      await until(() => (Atomics.load(stats, COMMITS) >= 1 && Atomics.load(stats, SCANNING) === 1) || exited !== null,
        240_000, detail);
      expect(exited, detail()).toBeNull();
      // Rendered through the group: the GPU worker completed work, and the
      // engine is a group member.
      const status = await host.getGpuStatus();
      expect(status, detail()).toMatchObject({ state: 'running', resets: 0 });
      expect(status!.completions, detail()).toBeGreaterThan(0);
      expect((await host.getMemoryGroupUsage())?.admission.processes, detail()).toBeGreaterThanOrEqual(1);
      expect(stderr, detail()).not.toMatch(/kandelo-gl: .*(lost|failed)/);
      return { stdout, stderr };
    } finally {
      await host.destroy();
    }
  }

  it.skipIf(without('freeciv-browser-bundle'))(`freeciv_reaches_its_first_swap${without('freeciv-browser-bundle') ? ` (${PARTIAL_COMMAND})` : ''}`, async () => {
    await firstSwap('/usr/bin/freeciv');
  }, 360_000);

  it.skipIf(without('scummvm'))(`scummvm_reaches_its_first_swap${without('scummvm') ? ` (${PARTIAL_COMMAND})` : ''}`, async () => {
    await firstSwap('/usr/bin/scummvm');
  }, 360_000);
});

// Slice 7 Task 3c: an SDL2 Wayland client whose GL cannot start. On a
// display machine with no WebGL 2, kandelo-gl's eglInitialize fails with
// ENODEV. SDL's GLES2 renderer recreates the window as an OpenGL window and
// tears the native window down before loading EGL; when the load fails it
// recreates the original window, and SDL 2.32.10's Wayland_DestroyWindow
// then dereferences the NULL window data (upstream 99ecc409cf75, "Fix
// Wayland_DestroyWindow SEGFAULT"). Linux faults there; Wasm has no
// unmapped page at address 0, so the read went on into libwayland, which
// aborted ("data is non-NULL with zero alloc", wl_array_add). sdl2's
// patch 0014 carries the upstream fix: the client reports its failure and
// exits instead. The compositor is pixman Sway, which needs no renderer.
describe('an SDL2 Wayland client without a renderer (slice 7 Task 3c)', () => {
  it.skipIf(without('freeciv-browser-bundle') || without('sway'))(`sdl2_wayland_client_reports_failed_egl_without_abort${
    without('freeciv-browser-bundle') || without('sway') ? ' (needs ./run.sh partial shell sway freeciv-browser-bundle ...)' : ''}`, async () => {
    let stderr = '';
    const host = new NodeKernelHost({
      rootfsImage: new Uint8Array(readFileSync(join(partialDir, partial!.file))), maxWorkers: 16,
      experimentalMemoryGroup: { maximumPages: 16384 },
      // No kgpuWebGL2Factory: the GPU worker runs the null backend.
      kgpuDisplay: {},
      onStdout: () => {},
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
      const sab = new SharedArrayBuffer(64);
      host.kmsSetDisplaySize(1, 640, 480);
      host.kmsAttachStats(1, sab);
      const swayEnv = ['LIBSEAT_BACKEND=noop', 'XDG_RUNTIME_DIR=/tmp', 'HOME=/home/maker', 'PATH=/usr/bin:/bin',
        'XDG_CONFIG_HOME=/usr/share/kandelo', 'FONTCONFIG_FILE=/usr/share/kandelo/fonts/fonts.conf', 'WLR_RENDERER=pixman'];
      await host.spawnFromVfs('/bin/bash', ['bash', '-c', 'exec /usr/bin/sway -c /usr/share/kandelo/sway/config'],
        { executionBackend: 'memory-group', uid: 1000, gid: 1000, env: swayEnv, stdin: new Uint8Array() });
      // Foot's start-up line: Sway's socket is up and serving clients.
      await until(() => /dead keys will not work/.test(stderr), 180_000, () => stderr.slice(-4000));
      const { exit } = await host.spawnFromVfs('/bin/bash', ['bash', '-c', 'exec /usr/bin/freeciv'], {
        executionBackend: 'memory-group', uid: 1000, gid: 1000,
        env: ['HOME=/tmp', 'PATH=/usr/bin:/bin', 'XDG_RUNTIME_DIR=/tmp', 'WAYLAND_DISPLAY=wayland-1'],
        stdin: new Uint8Array() });
      const code = await within(exit, 240_000, 'freeciv exit');
      const detail = `exit ${code}; ${stderr.slice(-3000)}`;
      expect(stderr, detail).toContain('Using Video Output: wayland');
      expect(stderr, detail).toContain('kandelo-gl: eglInitialize: this machine has no GPU renderer (ENODEV)');
      expect(stderr, detail).not.toContain('data is non-NULL with zero alloc');
      // SIGABRT is 128 + 6.
      expect(code, detail).not.toBe(134);
    } finally {
      await host.destroy();
    }
  }, 480_000);
});

// D6-1 and D6-2 (slice 6 Task 5 re-check): a grouped ScummVM exec under
// a small kernel heap. Found on the static engine, whose SDK group image
// was a 34.6 MB DEFLATE member of a lazy archive; the plugin engine's
// (slice 7 Task 9) is of the same order; reading it under kernelMaxPages 1280
// or 2048 cannot fit the kernel heap. (At 1024 pages this partial image
// does not load at all: the kernel refuses it with ENOMEM, as its
// metadata passes the 8 MiB rootfs budget, so no exec is reached.) The
// exec must fail with ENOMEM ("Out of memory" from the wrapper's exec),
// never trap the kernel
// (D6-1: miniz's infallible inflate became a Wasm unreachable) and never
// report another errno (D6-2: a second image-token cancel turned ENOMEM
// into EINVAL). The kernel must stay usable: a later spawn runs, which a
// trapped kernel instance could not do.
// Gated on the partial image like the first-swap cases above.
describe('a grouped exec that outgrows the kernel heap (slice 6 D6-1, D6-2)', () => {
  for (const kernelMaxPages of [1280, 2048]) {
    const skipNote = without('scummvm') ? ` (${PARTIAL_COMMAND})` : '';
    it.skipIf(without('scummvm'))(`grouped_exec_fails_enomem_at_${kernelMaxPages}_pages${skipNote}`, async () => {
      let stdout = '', stderr = '';
      const diagnostics: string[] = [];
      const image = new Uint8Array(readFileSync(join(partialDir, partial!.file)));
      expect(sha256(image), 'partial image digest').toBe(partial!.sha256);
      const host = new NodeKernelHost({
        rootfsImage: image, maxWorkers: 16, kernelMaxPages,
        experimentalMemoryGroup: { maximumPages: 16384 },
        onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
        onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
        onHostDiagnostic: event => diagnostics.push(event.message),
      });
      try {
        await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
        const spawn = (command: string) => host.spawnFromVfs('/bin/bash', ['bash', '-c', command], {
          executionBackend: 'memory-group', uid: 1000, gid: 1000, env: ['HOME=/tmp', 'PATH=/usr/bin:/bin'],
          stdin: new Uint8Array() });
        const detail = () => JSON.stringify({ stdout, stderr, diagnostics });
        const code = await within((await spawn('exec /usr/bin/scummvm')).exit, 120_000, 'the exec failure');
        expect(stderr, detail()).toMatch(/\/usr\/libexec\/scummvm: Out of memory\n/);
        expect(code, detail()).toBe(126);
        expect(diagnostics.join('\n'), detail()).not.toMatch(/unreachable|Invalid argument/);
        stdout = '';
        const alive = await within((await spawn('echo kernel-alive')).exit, 60_000, 'the follow-up spawn');
        expect(alive, detail()).toBe(0);
        expect(stdout, detail()).toBe('kernel-alive\n');
      } finally {
        await host.destroy().catch(() => {});
      }
    }, 300_000);
  }
});
