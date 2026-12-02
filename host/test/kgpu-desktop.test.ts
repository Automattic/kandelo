// Cage and Sway on kandelo-gl (Rust GPU slice 7 Task 2, rulings J2 and
// J4), on a Node kgpu display machine whose GPU worker renders with the
// WebGL 2 test double, as kgpu-demos.test.ts runs the slice 6 demos.
//
// The machine is built the way the shell image builds one: each package's
// ordinary output at its guest path and its grouped output where the shell
// composer installs it (sharedMemoryProgramPath(sha256(ordinary))), and
// the compositor launched by path with executionBackend "memory-group".
// Its children (Foot, bash, the SDL2 playground) exec inside the group, so
// each needs its own grouped output too. No WLR_RENDERER is set, so
// wlroots makes its automatic choice, the GLES2 renderer on the card's
// render node, and that renderer's EGL and GL are kandelo-gl.
//
// What Node shows: wlroots' EGL start-up on the GBM display (its first EGL
// call is eglGetPlatformDisplayEXT, Task 1 review M2), its GLES2 uploads of
// Foot's wl_shm buffers (the double reports them on a BroadcastChannel,
// `?trace=`), atomic commits completed at the GPU worker's vblanks, the
// explicit-sync ioctls of each frame (slice 7 Task 0 correction 2: the
// scene output's timelines, in Cage and in Sway), and the device's pinned
// frames after the compositor exits. What Node cannot show: frames (the double has
// no canvas, so the presenter draws nothing) and the cursor plane's
// contents. Task 3's browser spec shows those. The latch ordering of an
// IN_FENCE_FD commit behind the render pass's fence is pinned in the
// kernel, where it is decided (ring order, ruling G8): runtime-core
// `kgpu::tests::bo_tests::display_tests::explicit_sync_commit_waits_for_render_fence`.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { BroadcastChannel, MessageChannel, type MessagePort as NodeMessagePort } from 'node:worker_threads';
import { resolveBinary } from '../src/binary-resolver';
import { NodeKernelHost } from '../src/node-kernel-host';
import type { SyscallTraceEvent } from '../src/kernel-worker';
import { sharedMemoryProgramPath } from '../src/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../src/vfs/zip';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';
import { sessionRootfs } from './wlroots-session';

const root = resolve(import.meta.dirname, '../..');
const SIGTERM = 15;
/** The kernel's stats slots (kgpu-demos.test.ts): KMS commits and
 * whether the CRTC scans out. */
const COMMITS = 5, SCANNING = 9;
const IOCTL = 72;
// linux/input-event-codes.h
const EV_SYN = 0, EV_KEY = 1, SYN_REPORT = 0, KEY_E = 18, KEY_C = 46, KEY_H = 35, KEY_O = 24, KEY_ENTER = 28;
/** Types `echo` and Enter into the focused window, through the evdev
 * keyboard: Foot echoes each key and bash runs the line, so each key is
 * a damaged frame. */
function typeEcho(host: NodeKernelHost): void {
  for (const code of [KEY_E, KEY_C, KEY_H, KEY_O, KEY_ENTER]) {
    host.injectInputEventBatch([{ device: 0, ev_type: EV_KEY, code, value: 1 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
    host.injectInputEventBatch([{ device: 0, ev_type: EV_KEY, code, value: 0 }, { device: 0, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
  }
}
// include/uapi/drm/drm.h
const DRM_IOCTL_MODE_ATOMIC = 0xc03864bc, DRM_IOCTL_SYNCOBJ_TRANSFER = 0xc02064cc;
const DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE = 0xc01864c2, DRM_IOCTL_PRIME_FD_TO_HANDLE = 0xc00c642e;
const RGBA = 0x1908, UNSIGNED_BYTE = 0x1401;
/** Foot's background, as the test sets it. In Foot's XRGB8888 wl_shm
 * buffer its bytes are 30 20 10 xx; wlroots uploads that as GL_BGRA_EXT,
 * and kandelo-gl stages it for WebGL 2 as RGBA 10 20 30 xx. */
const FOOT_BACKGROUND = '102030';
const FONTS_CONF = `<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>/usr/share/fonts</dir>
  <cachedir>/tmp/fontconfig</cachedir>
  <alias><family>monospace</family><prefer><family>Inconsolata</family></prefer></alias>
</fontconfig>
`;
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
const sleep = (ms: number) => new Promise<void>(r => setTimeout(r, ms));
async function until(ready: () => boolean | Promise<boolean>, ms: number, detail: () => string): Promise<void> {
  for (const deadline = Date.now() + ms; !(await ready());) {
    if (Date.now() > deadline) throw Error(`timed out: ${detail()}`);
    await sleep(50);
  }
}
const within = <T>(promise: Promise<T>, ms: number, what: string) => Promise.race([promise,
  sleep(ms).then((): never => { throw Error(`${what} did not happen within ${ms} ms`); })]);

interface File { path: string; bytes: Uint8Array; mode: number }
/** A package's ordinary output at `guest` and its grouped output at the
 * composer's path. */
function grouped(guest: string, ordinaryPath: string, sharedPath: string): File[] {
  const ordinary = new Uint8Array(readFileSync(resolveBinary(ordinaryPath)));
  const archive = new Uint8Array(readFileSync(resolveBinary(sharedPath)));
  const entries = parseZipCentralDirectory(archive);
  expect(entries.map(entry => entry.fileName)).toEqual(['program.wasm']);
  return [{ path: guest, bytes: ordinary, mode: 0o755 },
    { path: sharedMemoryProgramPath(sha256(ordinary)), bytes: extractZipEntry(archive, entries[0]!), mode: 0o755 }];
}
const text = (path: string, body: string): File => ({ path, bytes: new TextEncoder().encode(body), mode: 0o644 });
/** Foot, bash for its shell (and for Sway's `exec`, as /bin/sh) and a
 * monospace font. */
function footFiles(): File[] {
  const bash = grouped('/bin/bash', 'programs/bash/bash.wasm', 'programs/bash/bash-shared.zip');
  return [
    ...grouped('/usr/bin/foot', 'programs/foot/foot.wasm', 'programs/foot/foot-shared.zip'),
    ...bash, { ...bash[0]!, path: '/bin/sh' },
    { path: '/usr/share/fonts/Inconsolata-Regular.ttf', bytes: new Uint8Array(readFileSync(join(root, 'third_party/Inconsolata-Regular.ttf'))), mode: 0o644 },
    text('/etc/fonts/fonts.conf', FONTS_CONF),
  ];
}
const FOOT = `/usr/bin/foot --term=vt100 --override=main.workers=0 --override=colors.background=${FOOT_BACKGROUND} /bin/bash --norc`;

interface Upload { call: string; width: number; height: number; format: number; type: number; first: number[] }
interface Machine {
  host: NodeKernelHost;
  stats: Int32Array;
  out: () => string;
  err: () => string;
  diagnostics: string[];
  uploads: Upload[];
  /** Every call the double traced, uploads and object lifetimes. */
  events: { call: string }[];
  syscalls: SyscallTraceEvent[];
  detail: () => string;
  close: () => Promise<void>;
}

/** A Node kgpu display machine with a memory group, the WebGL 2 double
 * (tracing its texture uploads) and a presenter port this test
 * acknowledges, as kgpu-demos.test.ts makes one. */
async function machine(compositor: 'cage' | 'sway', files: File[]): Promise<Machine> {
  let out = '', err = '';
  const diagnostics: string[] = [], uploads: Upload[] = [], events: { call: string }[] = [], syscalls: SyscallTraceEvent[] = [];
  const traceName = `kgpu-desktop-${randomUUID()}`;
  const trace = new BroadcastChannel(traceName);
  trace.onmessage = (event: unknown) => {
    const data = (event as { data: Upload }).data;
    events.push(data);
    if (data.call.startsWith('tex')) uploads.push(data);
  };
  const channel = new MessageChannel();
  channel.port2.on('message', (m: { sequence: number }) => channel.port2.postMessage({ type: 'frame-ack', sequence: m.sequence }));
  channel.port2.unref();
  const host = new NodeKernelHost({
    rootfsImage: await sessionRootfs(compositor, files), maxPages: 16384, kernelMaxPages: 2048, maxWorkers: 16,
    experimentalMemoryGroup: { maximumPages: 16384 },
    kgpuWebGL2Factory: new URL(`./support/kgpu-webgl2-double.ts?trace=${traceName}`, import.meta.url).href,
    kgpuDisplay: { port: channel.port1 as unknown as MessagePort },
    onStdout: (_pid, bytes) => { out += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { err += new TextDecoder().decode(bytes); },
    onHostDiagnostic: event => diagnostics.push(event.message),
  });
  await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
  const sab = new SharedArrayBuffer(64);
  host.kmsSetDisplaySize(1, 640, 480);
  host.kmsAttachStats(1, sab);
  host.setInputCanvasDims(640, 480);
  const stats = new Int32Array(sab);
  // Every ioctl, and the last 64 syscalls of any kind for a failure's detail.
  const recent: SyscallTraceEvent[] = [];
  const unsubscribe = host.subscribeSyscalls(event => {
    if (event.nr === IOCTL) syscalls.push(event);
    recent.push(event);
    if (recent.length > 64) recent.shift();
  });
  let live = 0;
  const detail = () => {
    live = 0;
    for (const { call } of events) live += call.startsWith('create') ? 1 : call.startsWith('delete') ? -1 : 0;
    return JSON.stringify({ stats: [...stats], uploads: uploads.length, live, out: out.slice(-3000), err: err.slice(-6000), diagnostics,
      recent: recent.map(e => e.decoded ?? `${e.pid} ${e.nr}`) });
  };
  return {
    host, stats, out: () => out, err: () => err, diagnostics, uploads, events, syscalls, detail,
    close: async () => { unsubscribe(); trace.close(); await host.destroy().catch(() => {}); },
  };
}
const WLROOTS_KGPU_ENV = ['LIBSEAT_BACKEND=noop', 'XDG_RUNTIME_DIR=/tmp', 'HOME=/tmp', 'PATH=/usr/bin:/bin'];
/** Types into Foot until `frames` more commits have completed. Keys
 * reach Foot only once the compositor has mapped and focused its window,
 * and wlroots drops them before that (foot-smoke.test.ts types in a loop
 * for the same reason), so one burst is not enough on a loaded machine. */
async function typeUntilFrames(m: Machine, frames: number, ms = 120_000): Promise<void> {
  const target = Atomics.load(m.stats, COMMITS) + frames;
  for (const deadline = Date.now() + ms; Atomics.load(m.stats, COMMITS) < target;) {
    if (Date.now() > deadline) throw Error(`timed out typing: ${m.detail()}`);
    typeEcho(m.host);
    for (const pause = Date.now() + 3_000; Date.now() < pause && Atomics.load(m.stats, COMMITS) < target;) await sleep(50);
  }
}
/** Ioctl requests one process made, by request number. */
function ioctls(m: Machine, pid: number, request: number): number {
  return m.syscalls.filter(e => e.pid === pid && (Number(e.args[1]) >>> 0) === request).length;
}
/** The upload of Foot's background, swizzled from BGRA to RGBA in staging. */
const footUploads = (m: Machine) => m.uploads.filter(u => u.format === RGBA && u.type === UNSIGNED_BYTE
  && u.first[0] === 0x10 && u.first[1] === 0x20 && u.first[2] === 0x30);
const unswizzled = (m: Machine) => m.uploads.filter(u => u.first[0] === 0x30 && u.first[1] === 0x20 && u.first[2] === 0x10);

beforeAll(() => assertFreshGpuExecutor(root));

describe('Cage on kandelo-gl (slice 7 Task 2)', () => {
  it('cage_gles2_presents_on_kgpu_display', async () => {
    const m = await machine('cage', [...grouped('/usr/bin/cage', 'programs/cage/cage.wasm', 'programs/cage/cage-shared.zip'), ...footFiles()]);
    try {
      const { pid, exit } = await m.host.spawnFromVfs('/usr/bin/cage', ['cage', '--', ...FOOT.split(' ')],
        { executionBackend: 'memory-group', env: WLROOTS_KGPU_ENV });
      let exited: number | null = null;
      void exit.then(code => { exited = code; }, () => { exited = -1; });
      // wlroots' automatic choice is its GLES2 renderer on kandelo-gl: its
      // EGL start-up on the GBM display (whose first call is
      // eglGetPlatformDisplayEXT) met every fatal check.
      await until(() => m.err().includes('Creating GLES2 renderer') || exited !== null, 120_000, m.detail);
      expect(m.err(), m.detail()).toContain('Using OpenGL ES 2.0 kandelo-gl');
      // Atomic commits, each a frame wlroots rendered with GLES2 into its
      // swapchain's kgpu BO and committed as a display record, each
      // completed at a GPU worker vblank (wlroots waits for its event
      // before the next). wlroots draws only on damage, so an idle Foot
      // makes a few; keys typed into Foot make more.
      await until(() => Atomics.load(m.stats, COMMITS) >= 3 || exited !== null, 120_000, m.detail);
      expect(exited, m.detail()).toBeNull();
      expect(Atomics.load(m.stats, SCANNING), m.detail()).toBe(1);
      await typeUntilFrames(m, 3);
      expect(await m.host.getGpuStatus(), m.detail()).toMatchObject({ state: 'running', workersStarted: 1, resets: 0 });
      // The renderer is GLES2 on kandelo-gl: Foot's wl_shm buffer reached
      // the GPU as a texture upload, its BGRA bytes swizzled to RGBA in the
      // driver's staging (Task 1, GL_EXT_texture_format_BGRA8888), and no
      // upload carried them unswizzled.
      await until(() => footUploads(m).length > 0, 60_000, m.detail);
      expect(unswizzled(m), m.detail()).toEqual([]);
      // No driver diagnostic and no wlroots error.
      expect(m.err(), m.detail()).not.toMatch(/^kandelo-gl: /m);
      expect(m.err(), m.detail()).not.toMatch(/\[ERROR\]/);
      // A group member, and no host diagnostic.
      expect((await m.host.getMemoryGroupUsage())?.admission.processes, m.detail()).toBeGreaterThanOrEqual(2);
      expect(m.diagnostics).toEqual([]);
      // SIGTERM ends the session; once the group empties no frame is
      // pinned for the device.
      expect(await m.host.signalProcess(pid, SIGTERM)).toBe(true);
      await within(exit, 60_000, 'cage exit after SIGTERM');
      await expect.poll(async () => {
        const usage = await m.host.getMemoryGroupUsage();
        return [usage?.admission.processes, usage?.backing?.devicePinnedFrames];
      }, { timeout: 15_000, interval: 100 }).toEqual([0, 0]);
    } finally {
      await m.close();
    }
  }, 360_000);

  it('explicit_sync_commit_waits_for_render_fence (Cage)', async () => {
    // Slice 7 Task 0 correction 2: wlroots' scene output keeps an in and
    // an out timeline whenever renderer and backend both have `timeline`,
    // in Cage as in Sway. Each frame's render pass exports its native
    // fence into the in-timeline (SYNCOBJ_FD_TO_HANDLE of the sync file,
    // then SYNCOBJ_TRANSFER), and the commit carries it as IN_FENCE_FD.
    // The kernel test named above pins what such a commit does on a
    // display machine: its scanout record follows the render submission in
    // the ring, so the flip latches only after the rendering it shows.
    const m = await machine('cage', [...grouped('/usr/bin/cage', 'programs/cage/cage.wasm', 'programs/cage/cage-shared.zip'), ...footFiles()]);
    try {
      const { pid } = await m.host.spawnFromVfs('/usr/bin/cage', ['cage', '--', ...FOOT.split(' ')],
        { executionBackend: 'memory-group', env: WLROOTS_KGPU_ENV });
      await until(() => Atomics.load(m.stats, COMMITS) >= 3, 120_000, m.detail);
      await typeUntilFrames(m, 3);
      const histogram = () => JSON.stringify(Object.entries(m.syscalls.filter(e => e.pid === pid)
        .reduce((h, e) => { const k = (Number(e.args[1]) >>> 0).toString(16); h[k] = (h[k] ?? 0) + 1; return h; }, {} as Record<string, number>)));
      // Each typed key's frame: the render pass's sync file imported into
      // the in-timeline, then transferred to the commit's point, and the
      // atomic commit. The trace drains every 250 ms.
      await until(() => ioctls(m, pid, DRM_IOCTL_SYNCOBJ_TRANSFER) >= 3
        && ioctls(m, pid, DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE) >= 3, 10_000, histogram);
      expect(ioctls(m, pid, DRM_IOCTL_MODE_ATOMIC), histogram()).toBeGreaterThanOrEqual(3);
    } finally {
      await m.close();
    }
  }, 360_000);
});

describe('Sway on kandelo-gl (slice 7 Task 2)', () => {
  const swayFiles = (config: string, extra: File[] = []) => [
    ...grouped('/usr/bin/sway', 'programs/sway/sway.wasm', 'programs/sway/sway-shared.zip'),
    ...footFiles(), ...extra, text('/etc/sway/config', `swaybg_command -\n${config}`),
  ];

  it('sway_gles2_composites_foot', async () => {
    const m = await machine('sway', swayFiles(`exec ${FOOT}\n`));
    try {
      const { pid: sway } = await m.host.spawnFromVfs('/usr/bin/sway', ['sway', '-V'], { executionBackend: 'memory-group', env: WLROOTS_KGPU_ENV });
      await until(() => footUploads(m).length > 0 && Atomics.load(m.stats, COMMITS) >= 3, 120_000, m.detail);
      expect(m.err(), m.detail()).toContain('Using OpenGL ES 2.0 kandelo-gl');
      expect(unswizzled(m), m.detail()).toEqual([]);
      expect(m.err(), m.detail()).not.toMatch(/^kandelo-gl: /m);
      expect(m.err(), m.detail()).not.toMatch(/\[ERROR\]/);
      // Explicit sync in Sway too (correction 2), on each typed key's frame.
      await typeUntilFrames(m, 3);
      await until(() => ioctls(m, sway, DRM_IOCTL_SYNCOBJ_TRANSFER) >= 3
        && ioctls(m, sway, DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE) >= 3, 60_000, m.detail);
      expect(await m.host.getGpuStatus(), m.detail()).toMatchObject({ state: 'running', resets: 0 });
      expect(m.diagnostics).toEqual([]);
    } finally {
      await m.close();
    }
  }, 360_000);

  it('pixman_sway_on_display_machine_scans_out_cpu_bo', async () => {
    // J2: WLR_RENDERER=pixman keeps working on a display machine. Its
    // swapchain is dumb buffers, which the GPU worker's presenter scans
    // out from the CPU; nothing reaches the guest's GL. wlroots lights the
    // CRTC with a blocking atomic modeset, and no other call of Sway's
    // touches the GPU: its display records are what start the GPU worker
    // (slice 7 Task 2 blocker B1, `kgpu_queue_noted_display`).
    const m = await machine('sway', swayFiles(`exec ${FOOT}\n`));
    try {
      await m.host.spawnFromVfs('/usr/bin/sway', ['sway', '-V'], { executionBackend: 'memory-group', env: [...WLROOTS_KGPU_ENV, 'WLR_RENDERER=pixman'] });
      await until(() => Atomics.load(m.stats, COMMITS) >= 3, 120_000, m.detail);
      expect(Atomics.load(m.stats, SCANNING), m.detail()).toBe(1);
      expect(m.err(), m.detail()).toContain('Creating pixman renderer');
      expect(m.err(), m.detail()).not.toContain('Creating GLES2 renderer');
      expect(footUploads(m), m.detail()).toEqual([]);
      expect(m.err(), m.detail()).not.toMatch(/^kandelo-gl: /m);
      expect(await m.host.getGpuStatus(), m.detail()).toMatchObject({ state: 'running', workersStarted: 1, resets: 0 });
    } finally {
      await m.close();
    }
  }, 360_000);
});


describe('the desktop programs reach the GPU only through kandelo-gl (J2)', () => {
  // Cage and Sway pass the positive check (one kandelo.kgpu.v2 import), so
  // an old-stack relink fails (slice 7 Task 0 correction 4). The programs
  // that draw no GL pass --no-gpu. Foot and swaybg are checked here, from
  // their built outputs, so that their recipes do not change (Task 2's
  // file list allows either).
  const check = (path: string, ...flags: string[]) =>
    spawnSync('python3', [join(root, 'scripts/check-kgpu-gl-imports.py'), ...flags, resolveBinary(path)!], { encoding: 'utf8' });
  it.each(['programs/cage/cage.wasm', 'programs/sway/sway.wasm'])('%s links kandelo-gl', path => {
    const r = check(path);
    expect(r.status, r.stderr).toBe(0);
  });
  it.each(['programs/sway/swaybar.wasm', 'programs/sway/swaynag.wasm', 'programs/sway/swaymsg.wasm',
    'programs/swaybg/swaybg.wasm', 'programs/foot/foot.wasm'])('%s has no GPU import', path => {
    const r = check(path, '--no-gpu');
    expect(r.status, r.stderr).toBe(0);
  });
});
