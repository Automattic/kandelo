// The modeset and SDL2 playground packages on kandelo-gl (Rust GPU slice 6
// Task 2a, rulings H1 and H2), on a Node kgpu display computer whose GPU
// worker renders with the WebGL 2 test double, as an embedder's factory
// supplies one (host/test/kgpu-host.test.ts).
//
// The computer is built the way the app builds one: the ordinary package
// output at its guest path, the package's grouped output where the shell
// composer installs it (sharedMemoryProgramPath(sha256(ordinary))), and
// the launch by path into a GPU memory group. The programs
// are the packages' own outputs, never converted in the test, so a recipe
// that did not move a program to kandelo-gl fails here.
//
// What Node cannot show: frames. The double has no canvas, so the GPU
// worker's presenter draws nothing and relays no frame to the display
// port (webgl/present.rs), and the presenter's stats slots
// (frames, size, presenter id) stay 0; the double also rasterizes only
// trivial programs. Nor does NodeComputer expose the device's pinned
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
import { resolveBinary, tryResolveBinaries } from '../src/shared/binary-resolver';
import { NodeComputer, internals } from '../src/owner/node/computer';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../../images/vfs/lib/zip';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';
import { resolvePackagePrefix } from './package-prefix';
import { DISPLAY_GROUP, TEST_MEMORY_GROUPS } from './support/memory-group';
import { evdevRecords } from "../src/input/host-input";
import { DEVICE_GROUPS } from './support/device-groups';

const root = resolve(import.meta.dirname, '../..');
const SIGTERM = 15;
const EV_SYN = 0, EV_KEY = 1, SYN_REPORT = 0, KEY_ESC = 1;
/** The kernel's stats slots: KMS commits and whether the CRTC scans out. */
const COMMITS = 5, SCANNING = 9;

/** The raylib examples the image carries here: one with no data and
 * one that asks for 4x multisampling and opens GLSL ES 1.00 shaders from
 * its category's resources. The gallery lists them sorted, so Enter runs
 * the first. */
const RAYLIB_EXAMPLES = ['core_3d_camera_first_person', 'shaders_basic_lighting'] as const;
const KEY_ENTER = 28, KEY_Q = 16;

let directory: string, rootfsImage: Uint8Array;
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

/** A package's ordinary output and its grouped output (the `-shared.zip`
 * the resolver derives with the SDK translator, holding `program.wasm`). */
function packageProgram(ordinaryPath: string, sharedPath: string): { ordinary: Uint8Array; grouped: Uint8Array } {
  const ordinary = new Uint8Array(readFileSync(ordinaryPath));
  const archive = new Uint8Array(readFileSync(sharedPath));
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
    const programs = [
      ['/usr/bin/modeset', 'programs/modeset/modeset.wasm', 'programs/modeset/modeset-shared.zip'],
      ['/usr/bin/sdl2', 'programs/sdl2-demo/sdl2.wasm', 'programs/sdl2-demo/sdl2-shared.zip'],
      ['/usr/bin/love', 'programs/love/love.wasm', 'programs/love/love-shared.zip'],
      ['/usr/bin/ffplay', 'programs/ffmpeg/ffplay.wasm', 'programs/ffmpeg/ffplay-shared.zip'],
      ['/usr/bin/raylib-gallery', 'programs/raylib/raylib-gallery.wasm', 'programs/raylib/raylib-gallery-shared.zip'],
      ...RAYLIB_EXAMPLES.map(name => [`/usr/libexec/raylib/examples/${name}`,
        `programs/raylib/${name}.wasm`, `programs/raylib/${name}-shared.zip`] as const),
    ] as const;
    // One batch: resolving a package-owned path checks its package's whole
    // output closure, and raylib's holds every example, so resolving each
    // path alone repeats that check per path.
    const RAYLIB_RESOURCES = 'programs/raylib/share/raylib-examples.zip';
    const relPaths = [...programs.flatMap(([, ordinary, shared]) => [ordinary, shared]), RAYLIB_RESOURCES];
    const resolved = tryResolveBinaries(relPaths);
    const located = (relPath: string) => {
      const path = resolved[relPaths.indexOf(relPath)];
      if (!path) throw Error(`${relPath} is not built`);
      return path;
    };
    for (const [guest, ordinaryPath, sharedPath] of programs) {
      const { ordinary, grouped } = packageProgram(located(ordinaryPath), located(sharedPath));
      ensureDirRecursive(fs, guest.slice(0, guest.lastIndexOf('/')));
      fs.writeFile(guest, ordinary, 0o755);
      const variant = sharedMemoryProgramPath(sha256(ordinary));
      ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf('/')));
      fs.writeFile(variant, grouped, 0o755);
    }
    // SDL opens libudev.so.1 to find its input devices (the sdl2 package's
    // runtime_libraries): libudev-zero's side module where the composer
    // installs it, and its grouped variant at the library's content address
    // (tools/xtask/src/vfs_image_build/resolver_inputs.rs).
    const udev = join(resolvePackagePrefix('libudev-zero'), 'lib');
    const library = new Uint8Array(readFileSync(join(udev, 'libudev.so')));
    ensureDirRecursive(fs, '/usr/lib');
    fs.writeFile('/usr/lib/libudev.so.1', library, 0o755);
    const udevVariant = sharedMemoryProgramPath(sha256(library));
    ensureDirRecursive(fs, udevVariant.slice(0, udevVariant.lastIndexOf('/')));
    fs.writeFile(udevVariant, new Uint8Array(readFileSync(join(udev, 'libudev-shared.wasm'))), 0o755);
    // The raylib examples' resources, from the package's own archive, at
    // the base the shell mounts it (/usr).
    const resources = new Uint8Array(readFileSync(located(RAYLIB_RESOURCES)));
    for (const entry of parseZipCentralDirectory(resources)) {
      if (entry.fileName.endsWith('/')) continue;
      const guest = `/usr/${entry.fileName}`;
      ensureDirRecursive(fs, guest.slice(0, guest.lastIndexOf('/')));
      fs.writeFile(guest, extractZipEntry(resources, entry), 0o644);
    }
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

interface Computer {
  host: NodeComputer;
  stats: Int32Array;
  stdout: () => string;
  stderr: () => string;
  diagnostics: string[];
  /** Frames the presenter relayed to the display port (display computers). */
  sinkFrames: number[];
  /** Settles when the display port's far end closes. */
  sinkClosed: Promise<void> | null;
}

/** A Node computer (a kgpu display computer, as every computer is) with a
 * memory group and the WebGL 2 double; `display` gives it a display port,
 * to which its presenter relays frames this test acknowledges, as
 * `attachKgpuDisplaySink` does. */
async function computer(display: boolean, options: { kernelMaxPages?: number } = { kernelMaxPages: 1024 }, trace?: string): Promise<Computer> {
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
  const host = new NodeComputer({
    maxProgramMemoryBytes: 1024 * 1024 * 1024,
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    onHostDiagnostic: event => diagnostics.push(event.message),
  }, {
    ...options,
    memoryGroups: TEST_MEMORY_GROUPS,
    kgpuWebGL2Factory: new URL(`./support/kgpu-webgl2-double.ts${trace ? `?trace=${trace}` : ''}`, import.meta.url).href,
    ...(port ? { displayPort: port as unknown as MessagePort } : {}),
  });
  await host.start({
    from: rootfsImage,
    kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
  });
  const sab = new SharedArrayBuffer(64);
  internals(host).kmsSetDisplaySize(1, 640, 480);
  internals(host).kmsAttachStats(1, sab);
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
    const m = await computer(true);
    try {
      const { pid, exit } = await internals(m.host).spawn('/usr/bin/modeset', ['modeset'], { memoryGroup: DISPLAY_GROUP });
      const detail = () => JSON.stringify({ stats: [...m.stats], frames: m.sinkFrames.length, stderr: m.stderr(), diagnostics: m.diagnostics });
      // A group member: the launch is the grouped output, not a fallback.
      expect((await internals(m.host).getMemoryGroupUsage())[0]?.admission.processes, detail()).toBe(1);
      // 30 KMS commits: a modeset, then page flips, each a frame
      // kandelo-gl rendered into the GBM surface's kgpu BO, and each flip
      // completed at a GPU worker vblank (the program waits for its event
      // before the next frame).
      await until(() => Atomics.load(m.stats, COMMITS) >= 30, 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(m.stderr()).toContain('fluid: simulation ready');
      expect(m.stderr()).toContain('fluid: modesetting rendered front');
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ state: 'running', workersStarted: 1, resets: 0 });
      // It runs until it is killed.
      expect(await m.host.signalProcess(pid, SIGTERM)).toBe(true);
      await within(exit, 30_000, 'modeset exit after SIGTERM');
      // Retirement follows the exit's publication: the group ends with its
      // last member, and the computer lists none.
      await expect.poll(() => internals(m.host).getMemoryGroupUsage(), { timeout: 10_000, interval: 50 }).toEqual([]);
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
    }
    // Destroying the computer retires its GPU worker, which owned the
    // display port's near end.
    await within(m.sinkClosed!, 10_000, 'display port close at computer destroy');
  }, 300_000);

  it('sdl2_first_swap_and_escape', async () => {
    const m = await computer(true);
    try {
      const { exit } = await internals(m.host).spawn('/usr/bin/sdl2', ['sdl2'], { memoryGroup: DISPLAY_GROUP });
      const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout(), stderr: m.stderr(), diagnostics: m.diagnostics });
      // SDL's KMSDRM video driver, its EGL window on kandelo-gl, and its
      // swaps: SDL commits each swapped frame to KMS (the first with a
      // modeset), so three commits are three swaps.
      await until(() => Atomics.load(m.stats, COMMITS) >= 3 && m.stdout().includes('sdl2: editor loaded'), 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(m.stderr(), detail()).not.toContain('ERROR');
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
      expect(m.stdout()).toContain('sdl2: SDL_Init OK (video=KMSDRM');
      // ESC on the evdev keyboard ends the playground cleanly.
      internals(m.host).reportInput(evdevRecords([0, EV_KEY, KEY_ESC, 1], [0, EV_SYN, SYN_REPORT, 0]));
      internals(m.host).reportInput(evdevRecords([0, EV_KEY, KEY_ESC, 0], [0, EV_SYN, SYN_REPORT, 0]));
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
    const m = await computer(true);
    try {
      const { exit } = await m.host.spawn('/usr/bin/modeset', ['modeset']);
      const code = await within(exit, 60_000, 'ordinary modeset exit');
      expect(code, m.stderr()).not.toBe(0);
      // One diagnostic from the driver naming the boundary, then the
      // program's own report.
      expect(m.stderr()).toContain('kandelo-gl: eglInitialize: the GPU serves only programs in the memory group that has it, '
        + 'and this process is not in that group (EOPNOTSUPP); on a kgpu display computer, start it from the dock, with '
        + '`kandelo-page-terminal --display=kms COMMAND`, or with `kandelo-memgroup` in that group\n');
      expect(m.stderr().match(/^kandelo-gl: /gm)).toHaveLength(1);
      expect(m.stderr()).toContain('fluid: eglInitialize failed (EGL error 0x3001)');
      expect(m.stderr()).not.toContain('fluid: simulation ready');
      expect(Atomics.load(m.stats, COMMITS)).toBe(0);
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ workersStarted: 0 });
    } finally {
      await m.host.destroy();
    }
  }, 120_000);

});

// Task 2b Step 3, bounded: Freeciv and ScummVM are too large to drive on
// the WebGL 2 double in useful time, so each runs only until SDL's swapped
// frame is scanned out, on the worktree's partial shell image
// (`./run.sh partial shell freeciv-browser-bundle scummvm`), which
// has their wrappers, data and grouped outputs where the composer puts
// them. Launched as a profile's command is: bash, grouped, execs the
// wrapper, which execs the engine in the same group. The computer is then
// destroyed (not SIGTERMed: a wrapper's supervisor would outlive the
// signal, and destroy is how the app retires a computer).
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
    const m = await computer(true);
    try {
      const { exit } = await internals(m.host).spawn('/usr/bin/love', ['love', '/usr/share/love-keygame'], {
        memoryGroup: DISPLAY_GROUP, env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp'] });
      const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout(), stderr: m.stderr(), diagnostics: m.diagnostics });
      // A group member, drawing through SDL's KMSDRM EGL window on
      // kandelo-gl: three drawn frames and their commits, scanned out.
      expect((await internals(m.host).getMemoryGroupUsage())[0]?.admission.processes, detail()).toBe(1);
      await until(() => Atomics.load(m.stats, COMMITS) >= 3 && m.stdout().includes('LOVE_KEYGAME_DRAWN'), 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
      expect(m.stderr(), detail()).not.toMatch(/kandelo-gl: |love: SDL2/);
      // Escape on the evdev keyboard reaches love.keypressed, which quits.
      internals(m.host).reportInput(evdevRecords([0, EV_KEY, KEY_ESC, 1], [0, EV_SYN, SYN_REPORT, 0]));
      internals(m.host).reportInput(evdevRecords([0, EV_KEY, KEY_ESC, 0], [0, EV_SYN, SYN_REPORT, 0]));
      expect(await within(exit, 60_000, 'love exit after Escape'), detail()).toBe(0);
      expect(m.stdout()).toContain('LOVE_KEYGAME_KEY escape');
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
    }
  }, 300_000);
});

// raylib 6.2 on its SDL platform with GRAPHICS_API_OPENGL_ES3: rlgl asks
// SDL for an OpenGL ES 3.0 context and compiles GLSL ES 3.00 shaders.
// raylib logs the context's own GL_VERSION and GL_SHADING_LANGUAGE_VERSION
// at InitWindow (rlgl.h rlLoadExtensions' device information), so an
// OpenGL ES 2.0 context, which kandelo-gl reports as "OpenGL ES 2.0
// kandelo-gl", fails these checks.
const RAYLIB_ES3_VERSION = /^INFO: {5}> Version: {2}OpenGL ES 3\.0 kandelo-gl$/gm;
const RAYLIB_ES3_GLSL = /^INFO: {5}> GLSL: {5}OpenGL ES GLSL ES 3\.00$/gm;
describe('raylib on kandelo-gl, OpenGL ES 3.0', () => {
  /** A key press on the evdev keyboard, held for a few frames as a person
   * holds one. raylib samples key state once per frame (IsKeyPressed
   * compares it with the previous frame's), so a press released within
   * the frame it began in is never seen. Frames stop when the key ends
   * the program, so `ended` also releases it. */
  async function press(m: Computer, code: number, ended: () => boolean) {
    internals(m.host).reportInput(evdevRecords([0, EV_KEY, code, 1], [0, EV_SYN, SYN_REPORT, 0]));
    const held = Atomics.load(m.stats, COMMITS);
    await until(() => Atomics.load(m.stats, COMMITS) >= held + 3 || ended(), 60_000, () => `key ${code} held for no frames`);
    internals(m.host).reportInput(evdevRecords([0, EV_KEY, code, 0], [0, EV_SYN, SYN_REPORT, 0]));
  }
  const contexts = (m: Computer) => [...m.stdout().matchAll(RAYLIB_ES3_VERSION)].length;
  /** What the WebGL 2 double traces of window storage: each multisampled
   * renderbuffer's sample count, and how many blits ran (a multisampled
   * window resolves into its frame by a blit at each swap). */
  function storageTrace(name: string) {
    const samples: number[] = [];
    let blits = 0;
    const channel = new BroadcastChannel(name);
    channel.onmessage = (event: MessageEvent) => {
      const data = event.data as { call?: string; samples?: number };
      if (data.call === 'renderbufferStorageMultisample') samples.push(data.samples!);
      if (data.call === 'blitFramebuffer') blits++;
    };
    return { samples, blits: () => blits, close: () => channel.close() };
  }

  it('raylib_gallery_runs_an_example_and_returns', async () => {
    const trace = storageTrace(`raylib-gallery-${process.pid}`);
    const m = await computer(true, undefined, `raylib-gallery-${process.pid}`);
    try {
      const { exit } = await internals(m.host).spawn('/usr/bin/raylib-gallery', ['raylib-gallery'], {
        memoryGroup: DISPLAY_GROUP, env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp'] });
      let exited: number | null = null;
      void exit.then(code => { exited = code; }, () => { exited = -1; });
      const detail = () => JSON.stringify({ exited, stats: [...m.stats], stdout: m.stdout().slice(-6000),
        stderr: m.stderr().slice(-4000), diagnostics: m.diagnostics });
      // The gallery's own OpenGL ES 3.0 context, and its frames scanned out.
      await until(() => (contexts(m) >= 1 && Atomics.load(m.stats, COMMITS) >= 3) || exited !== null, 240_000, detail);
      expect(exited, detail()).toBeNull();
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(m.stdout(), detail()).toMatch(RAYLIB_ES3_GLSL);
      expect(m.stdout(), detail()).toContain('INFO: DISPLAY: Device initialized successfully');
      // The list stays open a while first: a gallery whose frame timer
      // outlived its window (raylib 6.2 before its patch) froze on return
      // for as long as the list had been open.
      await sleep(8000);
      expect(exited, detail()).toBeNull();
      // Enter runs the selected (first) example in its own process, in
      // the group, on its own OpenGL ES 3.0 context; its commits follow
      // the gallery's.
      const before = Atomics.load(m.stats, COMMITS);
      await press(m, KEY_ENTER, () => exited !== null);
      await until(() => contexts(m) >= 2 && Atomics.load(m.stats, COMMITS) >= before + 3 || exited !== null, 240_000, detail);
      expect(exited, detail()).toBeNull();
      expect((await internals(m.host).getMemoryGroupUsage())[0]?.admission.processes, detail()).toBe(2);
      // Escape ends the example; the gallery reports its status and opens
      // its window again.
      await press(m, KEY_ESC, () => exited !== null);
      await until(() => contexts(m) >= 3 || exited !== null, 120_000, detail);
      expect(m.stderr(), detail()).toContain('raylib-gallery: core_3d_camera_first_person exited with status 0\n');
      // The reopened list keeps drawing: three frames in half the time the
      // list was open before the launch, which a stale frame timer would
      // spend waiting after the first.
      const reopened = Atomics.load(m.stats, COMMITS);
      await until(() => Atomics.load(m.stats, COMMITS) >= reopened + 3 || exited !== null, 4000, detail);
      expect(exited, detail()).toBeNull();
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
      // Q quits the gallery.
      await press(m, KEY_Q, () => exited !== null);
      expect(await within(exit, 60_000, 'raylib-gallery exit after Q'), detail()).toBe(0);
      // Neither asked for multisampling, so neither window has samples.
      expect(trace.samples.filter(n => n > 0), detail()).toEqual([]);
      // The gallery was the display group's last member, so the group ends
      // with it and the GPU worker hands off: it parks, and no fault counts.
      for (const deadline = Date.now() + 30_000; (await internals(m.host).getGpuStatus()).state !== 'parked';) {
        if (Date.now() > deadline) throw Error(`GPU did not park: ${JSON.stringify(await internals(m.host).getGpuStatus())}`);
        await sleep(20);
      }
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ state: 'parked', resets: 0 });
      expect(m.stdout() + m.stderr(), detail()).not.toMatch(/kandelo-gl: |WARNING: (SHADER|GL|DISPLAY|FBO)/);
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
      trace.close();
    }
  }, 600_000);

  it('raylib_multisampled_example_by_name_loads_its_shaders', async () => {
    const trace = storageTrace(`raylib-msaa-${process.pid}`);
    const m = await computer(true, undefined, `raylib-msaa-${process.pid}`);
    try {
      // `raylib-gallery NAME` runs the example in its category's directory,
      // where it opens resources/shaders/glsl100/lighting.vs and
      // lighting.fs. It sets FLAG_MSAA_4X_HINT, so SDL asks eglChooseConfig
      // for EGL_SAMPLE_BUFFERS 1 and EGL_SAMPLES 4.
      const { exit } = await internals(m.host).spawn('/usr/bin/raylib-gallery', ['raylib-gallery', 'shaders_basic_lighting'], {
        memoryGroup: DISPLAY_GROUP, env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp'] });
      let exited: number | null = null;
      void exit.then(code => { exited = code; }, () => { exited = -1; });
      const detail = () => JSON.stringify({ exited, stats: [...m.stats], stdout: m.stdout().slice(-6000),
        stderr: m.stderr().slice(-4000), diagnostics: m.diagnostics });
      await until(() => (contexts(m) >= 1 && Atomics.load(m.stats, COMMITS) >= 3) || exited !== null, 240_000, detail);
      expect(exited, detail()).toBeNull();
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(m.stdout(), detail()).toMatch(RAYLIB_ES3_GLSL);
      // Both files read from the example's directory and linked: raylib
      // names the program it loaded, and warns on a failed compile or link.
      expect(m.stdout(), detail()).toContain('INFO: FILEIO: [resources/shaders/glsl100/lighting.vs] Text file loaded successfully');
      expect(m.stdout(), detail()).toContain('INFO: FILEIO: [resources/shaders/glsl100/lighting.fs] Text file loaded successfully');
      expect(m.stdout(), detail()).toMatch(/^INFO: SHADER: \[ID \d+\] Program shader loaded successfully$/m);
      // A four-sample config was chosen: the window's color, depth and
      // stencil are four-sample renderbuffers, resolved into the frame by
      // blits. The double keeps one value per pixel, so this shows the
      // storage and resolve, not antialiased pixels; a browser shows those.
      // The trace arrives after the calls, so wait for it.
      await until(() => trace.samples.length > 0 && trace.blits() >= 3, 60_000,
        () => `samples ${JSON.stringify(trace.samples)}, blits ${trace.blits()}: ${detail()}`);
      expect(trace.samples.every(n => n === 4), JSON.stringify(trace.samples)).toBe(true);
      await press(m, KEY_ESC, () => exited !== null);
      expect(await within(exit, 60_000, 'shaders_basic_lighting exit after Escape'), detail()).toBe(0);
      expect(m.stdout() + m.stderr(), detail()).not.toMatch(/kandelo-gl: |WARNING: (SHADER|GL|DISPLAY|FBO)/);
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.host.destroy();
      trace.close();
    }
  }, 600_000);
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
    const m = await computer(true, {}, traceName);
    try {
      const { exit } = await internals(m.host).spawn('/usr/bin/ffplay',
        ['ffplay', '-loglevel', 'verbose', '-autoexit', '-f', 'lavfi', 'testsrc=duration=3:size=320x240:rate=10,format=yuv420p'],
        { memoryGroup: DISPLAY_GROUP, env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp'] });
      const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout().slice(-3000), stderr: m.stderr().slice(-3000), diagnostics: m.diagnostics });
      expect((await internals(m.host).getMemoryGroupUsage())[0]?.admission.processes, detail()).toBe(1);
      await until(() => Atomics.load(m.stats, COMMITS) >= 10, 180_000, detail);
      expect(Atomics.load(m.stats, SCANNING), detail()).toBe(1);
      expect(await internals(m.host).getGpuStatus()).toMatchObject({ state: 'running', resets: 0 });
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
      const m = await computer(true, {});
      try {
        const { exit } = await internals(m.host).spawn('/usr/bin/ffplay',
          ['ffplay', '-loglevel', 'verbose', '-f', 'lavfi', 'testsrc=duration=60:size=320x240:rate=10,format=yuv420p'],
          { memoryGroup: DISPLAY_GROUP, env: ['HOME=/tmp', 'XDG_RUNTIME_DIR=/tmp', ...extra] });
        const detail = () => JSON.stringify({ stats: [...m.stats], stdout: m.stdout().slice(-3000), stderr: m.stderr().slice(-3000), diagnostics: m.diagnostics });
        expect((await internals(m.host).getMemoryGroupUsage())[0]?.admission.processes, detail()).toBe(1);
        await until(() => Atomics.load(m.stats, COMMITS) >= 10, 180_000, detail);
        const KEY_Q = 16;
        internals(m.host).reportInput(evdevRecords([0, EV_KEY, KEY_Q, 1], [0, EV_SYN, SYN_REPORT, 0]));
        internals(m.host).reportInput(evdevRecords([0, EV_KEY, KEY_Q, 0], [0, EV_SYN, SYN_REPORT, 0]));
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
    const host = new NodeComputer({
      maxWorkers: 16,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      onHostDiagnostic: event => diagnostics.push(event.message),
    }, {
      memoryGroups: TEST_MEMORY_GROUPS,
      kgpuWebGL2Factory: new URL('./support/kgpu-webgl2-double.ts', import.meta.url).href,
    });
    try {
      expect(sha256(new Uint8Array(readFileSync(join(partialDir, partial!.file)))), 'partial image digest').toBe(partial!.sha256);
      await host.start({
        from: new Uint8Array(readFileSync(join(partialDir, partial!.file))),
        kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
      });
      const sab = new SharedArrayBuffer(64), stats = new Int32Array(sab);
      internals(host).kmsSetDisplaySize(1, 640, 480);
      internals(host).kmsAttachStats(1, sab);
      // The image's ordinary account (Freeciv refuses to run as root).
      const { exit } = await internals(host).spawn('/bin/bash', ['bash', '-c', `exec ${command}`], {
        memoryGroup: DISPLAY_GROUP, uid: 1000, gid: 1000, groups: DEVICE_GROUPS, env: ['HOME=/tmp', 'PATH=/usr/bin:/bin'],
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
      const status = await internals(host).getGpuStatus();
      expect(status, detail()).toMatchObject({ state: 'running', resets: 0 });
      expect(status!.completions, detail()).toBeGreaterThan(0);
      expect((await internals(host).getMemoryGroupUsage())[0]?.admission.processes, detail()).toBeGreaterThanOrEqual(1);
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
// display computer with no WebGL 2, kandelo-gl's eglInitialize fails with
// ENODEV. SDL's GLES2 renderer recreates the window as an OpenGL window and
// tears the native window down before loading EGL; when the load fails it
// recreates the original window, and SDL 2.32.10's Wayland_DestroyWindow
// then dereferences the NULL window data (upstream 99ecc409cf75, "Fix
// Wayland_DestroyWindow SEGFAULT"). Linux faults there; Wasm has no
// unmapped page at address 0, so the read went on into libwayland, which
// aborted ("data is non-NULL with zero alloc", wl_array_add). sdl2's
// patch 0014 carries the upstream fix: the client reports its failure and
// exits instead. The compositor is pixman Sway, which needs no renderer.
const WAYLAND_PACKAGES = ['sway', 'swaybg', 'foot', 'desktop-data', 'bibata-cursor-theme', 'freeciv-browser-bundle'];
describe('an SDL2 Wayland client without a renderer (slice 7 Task 3c)', () => {
  it.skipIf(WAYLAND_PACKAGES.some(without))(`sdl2_wayland_client_reports_failed_egl_without_abort${
    WAYLAND_PACKAGES.some(without) ? ` (needs ./run.sh partial shell ${WAYLAND_PACKAGES.join(' ')})` : ''}`, async () => {
    let stderr = '';
    const host = new NodeComputer({
      maxWorkers: 16,
      // No kgpuWebGL2Factory: the GPU worker runs the null backend.
      onStdout: () => {},
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    try {
      await host.start({
        from: new Uint8Array(readFileSync(join(partialDir, partial!.file))),
        kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
      });
      const sab = new SharedArrayBuffer(64);
      internals(host).kmsSetDisplaySize(1, 640, 480);
      internals(host).kmsAttachStats(1, sab);
      const swayEnv = ['LIBSEAT_BACKEND=noop', 'XDG_RUNTIME_DIR=/tmp', 'HOME=/home/maker', 'PATH=/usr/bin:/bin',
        'XDG_CONFIG_HOME=/usr/share/kandelo', 'FONTCONFIG_FILE=/usr/share/kandelo/fonts/fonts.conf', 'WLR_RENDERER=pixman'];
      // The compositor creates the display group and its client joins it.
      await internals(host).spawn('/bin/bash', ['bash', '-c', 'exec /usr/bin/sway -c /usr/share/kandelo/sway/config'],
        { memoryGroup: DISPLAY_GROUP, uid: 1000, gid: 1000, groups: DEVICE_GROUPS, env: swayEnv, stdin: new Uint8Array() });
      // Foot's start-up line: Sway's socket is up and serving clients.
      await until(() => /dead keys will not work/.test(stderr), 180_000, () => stderr.slice(-4000));
      const { exit } = await internals(host).spawn('/bin/bash', ['bash', '-c', 'exec /usr/bin/freeciv'], {
        memoryGroup: DISPLAY_GROUP, uid: 1000, gid: 1000, groups: DEVICE_GROUPS,
        env: ['HOME=/tmp', 'PATH=/usr/bin:/bin', 'XDG_RUNTIME_DIR=/tmp', 'WAYLAND_DISPLAY=wayland-1'],
        stdin: new Uint8Array() });
      const code = await within(exit, 240_000, 'freeciv exit');
      const detail = `exit ${code}; ${stderr.slice(-3000)}`;
      expect(stderr, detail).toContain('Using Video Output: wayland');
      expect(stderr, detail).toContain('kandelo-gl: eglInitialize: this computer has no GPU renderer (ENODEV)');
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
// (slice 7 Task 9) is of the same order; reading it under kernelMaxPages
// 1152 to 1408 cannot fit the kernel heap. (At 1504 pages it did not fit
// either, and at 1536 the program starts, measured on 1 January 2027; that
// limit moves with the sizes of the kernel and of ScummVM. At 1024 pages
// this partial image does not load at all: the kernel refuses it with
// ENOMEM, as its metadata passes the 8 MiB rootfs budget, so no exec is
// reached.) The exec must fail with ENOMEM
// ("Out of memory" from the wrapper's exec), never trap the kernel
// (D6-1: an allocation in miniz or in the zstd decoder that could not fail
// became a Wasm unreachable) and never
// report another errno (D6-2: a second image-token cancel turned ENOMEM
// into EINVAL). The kernel must stay usable: a later spawn runs, which a
// trapped kernel instance could not do.
// Gated on the partial image like the first-swap cases above.
describe('a grouped exec that outgrows the kernel heap (slice 6 D6-1, D6-2)', () => {
  for (const kernelMaxPages of [1152, 1280, 1408]) {
    const skipNote = without('scummvm') ? ` (${PARTIAL_COMMAND})` : '';
    it.skipIf(without('scummvm'))(`grouped_exec_fails_enomem_at_${kernelMaxPages}_pages${skipNote}`, async () => {
      let stdout = '', stderr = '';
      const diagnostics: string[] = [];
      const image = new Uint8Array(readFileSync(join(partialDir, partial!.file)));
      expect(sha256(image), 'partial image digest').toBe(partial!.sha256);
      const host = new NodeComputer({
        maxWorkers: 16,
        onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
        onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
        onHostDiagnostic: event => diagnostics.push(event.message),
      }, {
        kernelMaxPages,
        memoryGroups: TEST_MEMORY_GROUPS,
      });
      try {
        await host.start({
          from: image,
          kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
        });
        const spawn = (command: string) => internals(host).spawn('/bin/bash', ['bash', '-c', command], {
          // Each launch gets a group of its own: the first one's ends when
          // its program does.
          memoryGroup: DISPLAY_GROUP, uid: 1000, gid: 1000, groups: DEVICE_GROUPS, env: ['HOME=/tmp', 'PATH=/usr/bin:/bin'],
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
