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
// What Node shows: wlroots' EGL start-up on the GBM display (after its
// client-extension query and eglGetProcAddress, eglGetPlatformDisplayEXT
// with an EGLint {EGL_NONE}; the attribute walk is pinned natively in
// kandelo-gl `platform_base_ext_entry_point_bodies`), its GLES2 uploads of
// Foot's wl_shm buffers (the double reports them on a BroadcastChannel,
// `?trace=`), atomic commits completed at the GPU worker's vblanks, the
// explicit-sync ioctls of each frame (slice 7 Task 0 correction 2: the
// scene output's timelines, in Cage and in Sway), the device's pinned
// frames after the compositor exits, Sway's pixman renderer scanning out
// dumb buffers, and a Wayland EGL client's fronts composited by Sway
// (fixtures/kgpu-wayland-client.c, built in the test): the double traces
// the GPU worker's records and completions through the shell's factory
// observer, so the case sees Sway's submissions name the client's BOs
// READ only, the client's next frame reach the GPU worker while Sway's
// read is outstanding (ruling F19), and every object made for the client
// gone once it dies (the double numbers each object it traces). ScummVM
// from a developer-local partial image is an extra GL client case. What
// Node cannot show: frames (the double has no canvas, so the presenter
// draws nothing) and the cursor plane's contents. Task 3's browser spec
// shows those. The explicit-sync latch is pinned in the kernel, where it
// is decided: runtime-core `display_tests::explicit_sync_*` run wlroots'
// timeline sequence with a kgpu render fence and with a fence the ring
// does not order.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { BroadcastChannel, MessageChannel, type MessagePort as NodeMessagePort } from 'node:worker_threads';
import { resolveBinary, sourceOnlyBinaryRoot } from '../src/binary-resolver';
import { NodeKernelHost } from '../src/node-kernel-host';
import type { SyscallTraceEvent } from '../src/kernel-worker';
import { sharedMemoryProgramPath } from '../src/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../src/vfs/zip';
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';
import { sessionRootfs } from './wlroots-session';

const root = resolve(import.meta.dirname, '../..');
const SIGTERM = 15, SIGKILL = 9;
/** The kernel's stats slots (kgpu-demos.test.ts): KMS commits and
 * whether the CRTC scans out. */
const COMMITS = 5, SCANNING = 9;
const IOCTL = 72;
// linux/input-event-codes.h
const EV_SYN = 0, EV_KEY = 1, SYN_REPORT = 0, KEY_E = 18, KEY_C = 46, KEY_H = 35, KEY_O = 24, KEY_ENTER = 28;
const EV_REL = 2, REL_X = 0, EV_ABS = 3, ABS_X = 0, ABS_Y = 1;
// crates/shared/src/kgpu.rs DisplayOp words and the display record kind.
const KGPU_SUBMISSION_DISPLAY = 6, DISPLAY_SCANOUT = 1, DISPLAY_CURSOR = 4, SCANOUT_KGPU = 1;
interface DisplayRecord { display: number[]; buffers: [number, number][] }
/** The display records the GPU worker took, as the double traced them. */
function displayRecords(m: Machine): DisplayRecord[] {
  return (m.events as { call: string; kind?: number; display?: number[]; buffers?: [number, number][] }[])
    .filter(e => e.call === 'record' && e.kind === KGPU_SUBMISSION_DISPLAY && e.display !== undefined)
    .map(e => ({ display: e.display!, buffers: e.buffers ?? [] }));
}
/** Whether the record's image (a scanout's or cursor's buffer index) is a
 * kgpu BO entry, read. A hidden cursor names no buffer. */
function isBoRead(r: DisplayRecord): boolean {
  const index = r.display[0] === DISPLAY_SCANOUT ? r.display[3]! : r.display[2]!;
  const entry = r.buffers[index];
  return entry !== undefined && (entry[0] & (KGPU_ACCESS_BO | KGPU_ACCESS_READ)) === (KGPU_ACCESS_BO | KGPU_ACCESS_READ);
}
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
/** fixtures/kgpu-wayland-client.c's clear color, as the double stores it. */
const CLIENT_RGB = [0x40, 0x80, 0xc0, 0xff];
// include/generated abi (kgpu v2 records)
const KGPU_SUBMISSION_SUBMIT = 1, KGPU_COMPLETION_RETIRED = 1, KGPU_ACCESS_READ = 1, KGPU_ACCESS_WRITE = 2, KGPU_ACCESS_BO = 4;

/** A dependency's install prefix as the resolver reports it (the
 * libraries scripts/build-programs.sh links kgpu-egl-wayland with). A
 * test never builds packages, so a missing one is a provisioning error. */
function depPrefix(name: string, env: NodeJS.ProcessEnv): string {
  const configured = process.env.WASM_POSIX_XTASK_BIN;
  const host = configured ? '' : execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(/^host: (.+)$/m)![1]!;
  const prefix = execFileSync(configured ?? 'cargo', [...(configured ? [] : ['run', '-p', 'xtask', '--target', host, '--quiet', '--']),
    'build-deps', 'path', name], { cwd: root, encoding: 'utf8', env }).trim();
  if (!existsSync(prefix)) throw Error(`${name} is not resolved at ${prefix}; run scripts/build-programs.sh (or cargo xtask build-deps resolve ${name})`);
  return prefix;
}

/** fixtures/kgpu-wayland-client.c, linked as kgpu-egl-wayland is
 * (kandelo-gl, libwayland-client, libwayland's libwayland-egl, libffi,
 * libgbm, libdrm) with the xdg-shell glue wayland-scanner generates from
 * the resolved protocol XML, at its guest path and grouped. */
function waylandClientFiles(): File[] {
  // The default binary resolver can select a SourceOnly compositor while
  // still allowing standalone test programs outside its projection. Resolve
  // the client libraries with the same policy as the selected compositor.
  const sourceOnlySway = join(root, 'local-binaries/source-only-v1/programs/wasm32/sway/sway.wasm');
  const env = sourceOnlyBinaryRoot() !== null || resolveBinary('programs/sway/sway.wasm') === sourceOnlySway
    ? { ...process.env, WASM_POSIX_RESOLUTION_POLICY: 'source-only-v1' }
    : process.env;
  const wayland = depPrefix('libwayland', env), ffi = depPrefix('libffi', env);
  const xml = join(depPrefix('wayland-protocols', env), 'share/wayland-protocols/stable/xdg-shell/xdg-shell.xml');
  mkdirSync(join(root, '.scratch'), { recursive: true });
  const generated = mkdtempSync(join(root, '.scratch/kgpu-wayland-client-'));
  try {
    execFileSync('wayland-scanner', ['client-header', xml, join(generated, 'xdg-shell-client-protocol.h')]);
    execFileSync('wayland-scanner', ['private-code', xml, join(generated, 'xdg-shell-protocol.c')]);
    const fixture = compileSdkFixture(new URL('./fixtures/kgpu-wayland-client.c', import.meta.url), [
      `-I${generated}`, `-I${join(wayland, 'include')}`, join(generated, 'xdg-shell-protocol.c'),
      join(root, 'sysroot/lib/libEGL.a'), join(wayland, 'lib/libwayland-client.a'),
      join(wayland, 'lib/libwayland-egl.a'), join(ffi, 'lib/libffi.a'),
      join(root, 'sysroot/lib/libgbm.a'), join(root, 'sysroot/lib/libdrm.a'),
    ], { forkInstrument: true });
    try {
      const out = fixture.programPath + '.grouped.wasm';
      execFileSync(fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url)),
        [fixture.programPath, '-o', out], { stdio: 'pipe' });
      const ordinary = new Uint8Array(readFileSync(fixture.programPath));
      return [{ path: '/usr/bin/kgpu-wayland-client', bytes: ordinary, mode: 0o755 },
        { path: sharedMemoryProgramPath(sha256(ordinary)), bytes: new Uint8Array(readFileSync(out)), mode: 0o755 }];
    } finally { fixture.cleanup(); }
  } finally { rmSync(generated, { recursive: true, force: true }); }
}

interface Upload { call: string; width: number; height: number; format: number; type: number; first: number[] }
interface Machine {
  host: NodeKernelHost;
  stats: Int32Array;
  out: () => string;
  err: () => string;
  diagnostics: string[];
  uploads: Upload[];
  /** Every call the double traced (uploads, object lifetimes, clears,
   * draws, and the GPU worker's records and completions), with the
   * double's clock (`at`, ms since the epoch). */
  events: { call: string; at: number }[];
  syscalls: SyscallTraceEvent[];
  detail: () => string;
  close: () => Promise<void>;
}

/** A Node kgpu display machine with a memory group, the WebGL 2 double
 * (tracing its texture uploads) and a presenter port this test
 * acknowledges, as kgpu-demos.test.ts makes one. */
/** The GPU worker's live textures and renderbuffers: the executor's
 * storage for kgpu BOs and GL objects, as the double saw them made and
 * deleted. */
function liveObjects(m: Machine): number {
  const live = new Set<number>();
  for (const e of m.events as { call: string; id?: number | null }[]) {
    // delete*(null) and a second delete of one object delete nothing
    // (Task 2 review M3).
    if (e.id == null) continue;
    if (e.call.startsWith('create')) live.add(e.id);
    else if (e.call.startsWith('delete')) live.delete(e.id);
  }
  return live.size;
}

/** Objects the double made at or after `from` and before `to` (its
 * clock, ms since the epoch) and never deleted, each with the size and
 * first pixel of the first upload into it: whose storage outlived its
 * owner. The window is judged by the double's own timestamps, not by
 * arrival, because the trace arrives late (Task 2 review M3). */
function leftovers(m: Machine, from: number, to = Infinity): string[] {
  const made = new Map<number, string>();
  m.events.forEach(e => {
    const event = e as { call: string; at: number; id?: number; texture?: number; width?: number; height?: number; first?: number[] };
    if (event.at < from) return;
    if (event.call.startsWith('create') && event.id != null) {
      if (event.at < to) made.set(event.id, event.call);
    } else if (event.call.startsWith('delete') && event.id != null) made.delete(event.id);
    else if (event.call.startsWith('tex') && event.texture != null && made.get(event.texture) === 'createTexture') {
      made.set(event.texture, `createTexture ${event.width}x${event.height} ${event.first?.join(',') ?? ''}`);
    }
  });
  return [...made].map(([id, what]) => `${id}: ${what}`);
}

async function machine(compositor: 'cage' | 'sway', files: File[], image?: Uint8Array, doubleParams = ''): Promise<Machine> {
  let out = '', err = '';
  const diagnostics: string[] = [], uploads: Upload[] = [], events: { call: string; at: number }[] = [], syscalls: SyscallTraceEvent[] = [];
  const traceName = `kgpu-desktop-${randomUUID()}`;
  const trace = new BroadcastChannel(traceName);
  trace.onmessage = (event: unknown) => {
    const data = (event as { data: Upload & { at: number } }).data;
    events.push(data);
    if (data.call.startsWith('tex')) uploads.push(data);
  };
  const channel = new MessageChannel();
  channel.port2.on('message', (m: { sequence: number }) => channel.port2.postMessage({ type: 'frame-ack', sequence: m.sequence }));
  channel.port2.unref();
  const host = new NodeKernelHost({
    rootfsImage: image ?? await sessionRootfs(compositor, files), maxPages: 16384, ...(image ? {} : { kernelMaxPages: 2048 }), maxWorkers: 16,
    experimentalMemoryGroup: { maximumPages: 16384 },
    kgpuWebGL2Factory: new URL(`./support/kgpu-webgl2-double.ts?trace=${traceName}${doubleParams ? `&${doubleParams}` : ''}`,
      import.meta.url).href,
    displayPort: channel.port1 as unknown as MessagePort,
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
  const machine: Machine = {
    host, stats, out: () => out, err: () => err, diagnostics, uploads, events, syscalls,
    detail: () => JSON.stringify({ stats: [...stats], uploads: uploads.length, live: liveObjects(machine), out: out.slice(-3000),
      err: err.slice(-6000), diagnostics, recent: recent.map(e => e.decoded ?? `${e.pid} ${e.nr}`) }),
    close: async () => { unsubscribe(); trace.close(); await host.destroy().catch(() => {}); },
  };
  return machine;
}
/** The Wayland socket Sway listens on, from its log (Task 2 review M6):
 * Sway takes the first free `wayland-N`. */
function swaySocket(m: Machine): string | null {
  return /Running compositor on wayland display '([^']+)'/.exec(m.err())?.[1] ?? null;
}
/** Wait until the double has traced something at or after `time` (its
 * clock): the channel delivers one sender's events in order, so every
 * event stamped before `time` has then arrived. */
async function traceCaughtUp(m: Machine, time: number): Promise<void> {
  await until(() => m.events.some(e => e.at >= time), 60_000, () => `no trace event after ${time}; ${m.detail()}`);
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
type Traced = { call: string; at: number; kind?: number; context?: number; seqno?: number; buffers?: [number, number][] };
const isSubmit = (e: Traced) => e.call === 'record' && e.kind === KGPU_SUBMISSION_SUBMIT;
/** A client's frames, in the GPU worker's own order since `from`: each
 * submission of a context outside `compositor` that writes a kgpu BO,
 * and whether a later submission of the compositor's context read that
 * BO (ruling F19: a composite names the client front BO|READ), i.e. the
 * compositor drew what the client drew. */
function clientFrames(m: Machine, from: number, compositor: Set<number>): { context: number; bo: number; composited: boolean }[] {
  const frames: { context: number; bo: number; composited: boolean }[] = [];
  const latest = new Map<number, { context: number; bo: number; composited: boolean }>();
  for (const e of m.events as Traced[]) {
    if (e.at < from || !isSubmit(e)) continue;
    for (const [access, bo] of e.buffers!) {
      if (!(access & KGPU_ACCESS_BO)) continue;
      if (!compositor.has(e.context!) && access & KGPU_ACCESS_WRITE) {
        const frame = { context: e.context!, bo, composited: false };
        frames.push(frame);
        latest.set(bo, frame);
      } else if (compositor.has(e.context!) && access & KGPU_ACCESS_READ && latest.has(bo)) latest.get(bo)!.composited = true;
    }
  }
  return frames;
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
      // EGL start-up on the GBM display (eglGetPlatformDisplayEXT after its
      // client-extension query) met every fatal check.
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
      // The display records the GPU worker received (slice 7 Task 2 plan
      // Step 1, restored by Task 3 ruling C4): at least 10 scanouts of the
      // primary plane latch a kgpu BO (source kind 1, its buffer entry a
      // BO entry read), never a CPU BO, and once the pointer moves the
      // cursor plane carries a kgpu BO too (wlroots' cursor buffer from
      // the same GBM allocator).
      await typeUntilFrames(m, 10);
      const scanouts = displayRecords(m).filter(r => r.display[0] === DISPLAY_SCANOUT);
      expect(scanouts.filter(r => r.display[2] === SCANOUT_KGPU && isBoRead(r)).length, m.detail()).toBeGreaterThanOrEqual(10);
      expect(scanouts.filter(r => r.display[2] !== SCANOUT_KGPU), m.detail()).toEqual([]);
      const cursorBo = () => displayRecords(m).some(r => r.display[0] === DISPLAY_CURSOR && isBoRead(r));
      await until(() => {
        m.host.injectInputEventBatch([{ device: 1, ev_type: EV_REL, code: REL_X, value: 7 },
          { device: 1, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
        return cursorBo();
      }, 60_000, m.detail);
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

  it('ordinary_pixman_sway_on_display_machine_is_refused_dumb_buffers', async () => {
    // Slice 7 Task 3, the Gate 7 ruling: the GPU worker scans out only a
    // dumb buffer's memory-group storage, so an ordinary process is refused
    // one (EOPNOTSUPP from MODE_CREATE_DUMB, runtime-core
    // `ordinary_dumb_buffer_refused_on_display_machine`) rather than
    // shown black. Here pixman Sway runs ordinary, as one typed in a
    // display machine's ordinary terminal does: no frame reaches the CRTC.
    const m = await machine('sway', swayFiles(`exec ${FOOT}\n`));
    try {
      await m.host.spawnFromVfs('/usr/bin/sway', ['sway', '-V'], { env: [...WLROOTS_KGPU_ENV, 'WLR_RENDERER=pixman'] });
      // wlroots' drm_dumb allocator reports the ioctl's errno (musl's
      // strerror(EOPNOTSUPP) is "Not supported").
      await until(() => m.err().includes('Failed to create DRM dumb buffer: Not supported'), 120_000, m.detail);
      expect(m.err(), m.detail()).toContain('Creating pixman renderer');
      expect(m.err(), m.detail()).not.toContain('Allocated ');
      expect(Atomics.load(m.stats, COMMITS), m.detail()).toBe(0);
      expect(Atomics.load(m.stats, SCANNING), m.detail()).toBe(0);
    } finally {
      await m.close();
    }
  }, 360_000);

  it('sway_gles2_composites_foot_and_gl_client, then client_exit_releases_dmabuf_bo', async () => {
    // Slice 7 Task 2 review I1/I2: a Wayland EGL client on kandelo-gl
    // (fixtures/kgpu-wayland-client.c, built here, so CI runs this) inside
    // grouped Sway. It clears every frame to CLIENT_RGB and swaps, with
    // no frame throttle. The double holds each GPU fence 40 ms, so Sway's
    // read of a client front is outstanding long enough to see what the
    // client does meanwhile.
    const m = await machine('sway', swayFiles(`exec ${FOOT}\n`, waylandClientFiles()), undefined, 'fences=hold40');
    try {
      const env = WLROOTS_KGPU_ENV;
      const { pid: sway } = await m.host.spawnFromVfs('/usr/bin/sway', ['sway', '-V'], { executionBackend: 'memory-group', env });
      await until(() => footUploads(m).length > 0 && Atomics.load(m.stats, COMMITS) >= 3 && swaySocket(m) !== null,
        180_000, m.detail);
      await sleep(2_000);
      const clientStart = Date.now();
      const client = await m.host.spawnFromVfs('/usr/bin/kgpu-wayland-client', ['kgpu-wayland-client'],
        { executionBackend: 'memory-group', env: [...env, `WAYLAND_DISPLAY=${swaySocket(m)}`] });
      let exited: number | null = null;
      void client.exit.then(code => { exited = code; }, () => { exited = -1; });
      type Traced = { call: string; at: number; target?: number | null; color?: number[]; sampled?: (number | null)[];
        kind?: number; context?: number; seqno?: number; buffers?: [number, number][] };
      const events = () => (m.events as Traced[]).filter(e => e.at >= clientStart);
      // The client's fronts: the color images it cleared to its color.
      const fronts = () => new Set(events().filter(e => e.call === 'clear' && e.color?.join() === CLIENT_RGB.join())
        .map(e => e.target!));
      // Sway composited the client: a draw into another image sampled one
      // of the client's fronts, i.e. the dma-buf EGLImage Sway imported
      // is the client front's own storage, and Sway's GLES2 pass read it.
      const composites = () => events().filter(e => e.call === 'draw' && e.sampled!.some(t => fronts().has(t!))
        && !fronts().has(e.target!));
      await until(() => composites().length >= 3 || exited !== null, 300_000, m.detail);
      expect(exited, m.detail()).toBeNull();
      expect(m.out(), m.detail()).toMatch(/^client size \d+ \d+$/m);
      // In the ring: the client's context writes its fronts, and Sway's
      // context names them READ only (ruling F19: each submission lists
      // only the BOs it touches, with the access it makes).
      const submits = () => events().filter(e => e.call === 'record' && e.kind === KGPU_SUBMISSION_SUBMIT);
      const writers = new Map<number, number>();
      await until(() => {
        writers.clear();
        for (const e of submits()) for (const [access, bo] of e.buffers!) if (access & KGPU_ACCESS_WRITE) writers.set(bo, e.context!);
        return submits().some(e => e.buffers!.some(([, bo]) => writers.has(bo) && writers.get(bo) !== e.context));
      }, 60_000, () => {
        // Each context's BOs and accesses, and the BOs created meanwhile.
        const by = new Map<number, Set<string>>();
        for (const e of submits()) for (const [access, bo] of e.buffers!) {
          if (!by.has(e.context!)) by.set(e.context!, new Set());
          by.get(e.context!)!.add(`${bo}:${access}`);
        }
        const created = (m.events as Traced[]).filter(e => e.call === 'record' && (e as { bo?: number[] }).bo)
          .map(e => (e as { bo?: number[] }).bo!.join('x'));
        return `no cross-context read: ${JSON.stringify([...by].map(([c, s]) => [c, [...s]]))} created ${created.join(' ')}; ${m.detail()}`;
      });
      const crossReads = submits().flatMap(e => e.buffers!.filter(([, bo]) => writers.has(bo) && writers.get(bo) !== e.context)
        .map(([access, bo]) => ({ reader: e.context!, seqno: e.seqno!, access, bo, writer: writers.get(bo)! })));
      const readers = new Set(crossReads.map(r => r.reader)), clientContexts = new Set(crossReads.map(r => r.writer));
      expect(readers.size, JSON.stringify(crossReads.slice(0, 8))).toBe(1);
      expect(clientContexts.size, JSON.stringify(crossReads.slice(0, 8))).toBe(1);
      for (const r of crossReads) expect(r.access, JSON.stringify(r)).toBe(KGPU_ACCESS_BO | KGPU_ACCESS_READ);
      const [swayContext] = readers, [clientContext] = clientContexts;
      // The client's submissions name only its own window's BOs: never
      // one of Sway's (its swapchain), so nothing of Sway's can make the
      // client wait. (A client submission may name its window's anchor BO
      // READ, kandelo-gl's surface registration, egl/window.rs.)
      const clientBos = new Set([...writers].filter(([, context]) => context === clientContext).map(([bo]) => bo));
      const swayBos = new Set([...writers].filter(([, context]) => context === swayContext).map(([bo]) => bo));
      for (const e of submits().filter(e => e.context === clientContext)) {
        for (const [, bo] of e.buffers!) expect(swayBos.has(bo), `${JSON.stringify(e)} names Sway's BO ${bo}`).toBe(false);
      }
      // F19: while one of Sway's reads of a client front was still on the
      // GPU (its submission in, its retirement not yet out), the client's
      // next frame, into another front, reached the GPU worker: Sway's
      // read did not serialize the client. The trace is in the GPU
      // worker's own order.
      const clientFrameDuringRead = () => {
        const open = new Map<number, number>(); // Sway seqno -> client BO it reads
        for (const e of m.events as Traced[]) {
          if (e.at < clientStart) continue;
          if (e.call === 'completion' && e.kind === KGPU_COMPLETION_RETIRED && e.context === swayContext) open.delete(e.seqno!);
          if (e.call !== 'record' || e.kind !== KGPU_SUBMISSION_SUBMIT) continue;
          if (e.context === swayContext) {
            const read = e.buffers!.find(([, bo]) => clientBos.has(bo));
            if (read) open.set(e.seqno!, read[1]);
          } else if (e.context === clientContext && open.size > 0) {
            const reading = new Set(open.values());
            if (e.buffers!.some(([access, bo]) => access & KGPU_ACCESS_WRITE && !reading.has(bo))) return true;
          }
        }
        return false;
      };
      await until(clientFrameDuringRead, 60_000, () => `no client frame during a read of Sway's; ${m.detail()}`);
      expect(m.err(), m.detail()).not.toMatch(/^kandelo-gl: /m);
      expect(m.out(), m.detail()).not.toMatch(/^client: .* failed/m);
      // client_exit_releases_dmabuf_bo: the client dies holding its
      // fronts, one of them imported and sampled by Sway. Once Sway lets
      // go of them, every object the GPU worker made while the client ran
      // is gone: the fronts' storage, the client context's objects and
      // Sway's textures of the client's buffers. The exception is the
      // backend's black texture of a target, a 1x1 (0, 0, 0, 255) that an
      // unbound unit samples, made once and shared by every context for
      // the worker's life (webgl2-backend.ts `blackTexture`).
      const killedAt = Date.now();
      expect(await m.host.signalProcess(client.pid, SIGKILL)).toBe(true);
      await within(client.exit, 30_000, 'the client exit after SIGKILL');
      await traceCaughtUp(m, killedAt);
      const leaked = () => leftovers(m, clientStart, killedAt).filter(object => !object.endsWith(': createTexture 1x1 0,0,0,255'));
      await until(() => leaked().length === 0, 60_000,
        () => `made while the client ran and still live: ${leaked().join(', ')}; ${m.detail()}`);
      expect(await m.host.getGpuStatus(), m.detail()).toMatchObject({ state: 'running', resets: 0 });
      expect(ioctls(m, sway, DRM_IOCTL_MODE_ATOMIC), m.detail()).toBeGreaterThan(0);
    } finally {
      await m.close();
    }
  }, 900_000);
});


describe('the desktop programs reach the GPU only through kandelo-gl (J2)', () => {
  // Cage and Sway pass the positive check (one kandelo.kgpu.v2 import), so
  // an old-stack relink fails (slice 7 Task 0 correction 4). The programs
  // that draw no GL pass --no-gpu. Foot and swaybg are checked here, from
  // their built outputs, so that their recipes do not change (Task 2's
  // file list allows either).
  const checkFile = (file: string, ...flags: string[]) =>
    spawnSync('python3', [join(root, 'scripts/check-kgpu-gl-imports.py'), ...flags, file], { encoding: 'utf8' });
  const check = (path: string, ...flags: string[]) => checkFile(resolveBinary(path)!, ...flags);
  it.each(['programs/cage/cage.wasm', 'programs/sway/sway.wasm'])('%s links kandelo-gl', path => {
    const r = check(path);
    expect(r.status, r.stderr).toBe(0);
  });
  // The grouped (fork-instrumented, shared-memory) programs a display
  // machine runs (Task 2 review M5).
  const checkGrouped = (path: string, ...flags: string[]) => {
    const archive = new Uint8Array(readFileSync(resolveBinary(path)!));
    const entries = parseZipCentralDirectory(archive);
    mkdirSync(join(root, '.scratch'), { recursive: true });
    const directory = mkdtempSync(join(root, '.scratch/kgpu-desktop-grouped-'));
    try {
      const file = join(directory, 'program.wasm');
      writeFileSync(file, extractZipEntry(archive, entries.find(entry => entry.fileName === 'program.wasm')!));
      return checkFile(file, ...flags);
    } finally { rmSync(directory, { recursive: true, force: true }); }
  };
  it.each(['programs/cage/cage-shared.zip', 'programs/sway/sway-shared.zip'])('%s links kandelo-gl', path => {
    const r = checkGrouped(path);
    expect(r.status, r.stderr).toBe(0);
  });
  // SFWBar (Task 3 review I2): its installed binary, plain and grouped,
  // imports no kgpu interface, so it does not link kandelo-gl and makes no
  // kgpu call; the package installs no loadable module beside it. Old-stack
  // GL leaves no import (slice 7 Task 0 census), so this cannot rule it
  // out: the browser's sfwbar_makes_no_gl_call checks that no old-stack
  // refusal line appears while SFWBar runs.
  it.each(['programs/sway/swaybar.wasm', 'programs/sway/swaynag.wasm', 'programs/sway/swaymsg.wasm',
    'programs/swaybg/swaybg.wasm', 'programs/foot/foot.wasm', 'programs/sfwbar/sfwbar.wasm'])('%s has no GPU import', path => {
    const r = check(path, '--no-gpu');
    expect(r.status, r.stderr).toBe(0);
  });
  it('programs/sfwbar/sfwbar-shared.zip has no GPU import', () => {
    const r = checkGrouped('programs/sfwbar/sfwbar-shared.zip', '--no-gpu');
    expect(r.status, r.stderr).toBe(0);
  });
});

// An SDL2 GL client inside Sway: ScummVM, from the worktree's partial
// shell image, which has its wrapper, data and grouped outputs where the
// composer puts them, gated as kgpu-demos.test.ts gates its ScummVM case
// (developer-local, never silently passed). Its wrapper sees Sway's
// socket and leaves SDL to choose Wayland; its fronts are XBGR8888 kgpu
// BOs sent over linux-dmabuf.
//
// WHY ScummVM and not Freeciv (slice 7 Task 2, blocker B2): Freeciv draws
// its main menu once and then idles, redrawing only what changes (one
// flip, as the browser smoke shows). Inside Sway on Node it does the
// same: its one frame maps the window and Sway composites it, then
// nothing is damaged, so a case waiting for the compositor to keep
// drawing for it waits forever. ScummVM's launcher draws again when Sway
// tiles it. The SDL2 playground forces KMSDRM and kgpu-egl-wayland
// brings its own compositor, so neither can stand in.
const partialDir = join(root, 'local-binaries/partial');
const partial: { file: string; sha256: string; packages: string[] } | null =
  existsSync(join(partialDir, 'partial.json')) ? JSON.parse(readFileSync(join(partialDir, 'partial.json'), 'utf8')) : null;
const PARTIAL_PACKAGES = ['sway', 'foot', 'scummvm'];
const withoutPartial = PARTIAL_PACKAGES.some(pkg => !partial?.packages.includes(pkg));
const PARTIAL_NOTE = withoutPartial ? ` (needs ./run.sh partial shell ${PARTIAL_PACKAGES.join(' ')}; developer-local, CI does not run it)` : '';
describe('an SDL2 GL client inside Sway (slice 7 Task 2)', () => {
  it.skipIf(withoutPartial)(`scummvm_in_sway_composites_then_frees_its_storage (developer-local extra)${PARTIAL_NOTE}`, async () => {
    const image = new Uint8Array(readFileSync(join(partialDir, partial!.file)));
    expect(sha256(image), 'partial image digest').toBe(partial!.sha256);
    const m = await machine('sway', [], image);
    try {
      // The image's ordinary account, and its fonts as the desktop
      // profiles name them (images/vfs/scripts/build-source-rootfs-shell-image.ts).
      const env = [...WLROOTS_KGPU_ENV, 'FONTCONFIG_FILE=/usr/share/kandelo/fonts/fonts.conf'];
      const user = { executionBackend: 'memory-group' as const, uid: 1000, gid: 1000, stdin: new Uint8Array() };
      const { pid: sway } = await m.host.spawnFromVfs('/bin/bash', ['bash', '-c',
        `printf 'swaybg_command -\\nexec ${FOOT}\\n' > /tmp/sway.conf && exec sway -V -c /tmp/sway.conf`], { ...user, env });
      await until(() => footUploads(m).length > 0 && Atomics.load(m.stats, COMMITS) >= 3 && swaySocket(m) !== null,
        180_000, m.detail);
      await sleep(2_000);
      const before = liveObjects(m);
      const clientStart = Date.now();
      const commitsBefore = Atomics.load(m.stats, COMMITS);
      const importsBefore = ioctls(m, sway, DRM_IOCTL_PRIME_FD_TO_HANDLE);
      const client = await m.host.spawnFromVfs('/bin/bash', ['bash', '-c', 'exec /usr/bin/scummvm'],
        { ...user, env: [...env, `WAYLAND_DISPLAY=${swaySocket(m)}`] });
      let exited: number | null = null;
      void client.exit.then(code => { exited = code; }, () => { exited = -1; });
      // Sway imported the client's dma-buf on its render node.
      await until(() => ioctls(m, sway, DRM_IOCTL_PRIME_FD_TO_HANDLE) > importsBefore || exited !== null, 300_000, m.detail);
      // What a person sees, judged in the ring rather than by counting
      // Sway's frames: every frame ScummVM drew reached the screen, and
      // ScummVM draws again when the pointer moves over it. The launcher
      // draws only when something changes (its first frame, its redraw at
      // the size Sway tiled it to, then nothing), and Sway composites only
      // on damage, coalescing client frames that arrive together. So the
      // number of display commits after the client starts depends on how
      // far apart its frames land, not on whether any was shown. After
      // round 11's rebuild ScummVM's three start-up frames came within
      // 0.3 s and Sway drew four output frames for them, each sampling
      // the client front just written (slice 7 round 12); counting five
      // commits then waited forever on an idle, correct desktop.
      const swayContexts = new Set((m.events as Traced[]).filter(e => e.at < clientStart && isSubmit(e)).map(e => e.context!));
      // Wait until ScummVM has drawn, its newest frame is on screen, and
      // it has drawn nothing more for 3 s: the idle launcher. (A frame
      // the client replaced before Sway rendered is legitimately never
      // shown, so only the newest is required.)
      const frames = () => clientFrames(m, clientStart, swayContexts);
      const current = () => frames().length > 0 && frames().at(-1)!.composited;
      let settled = { count: -1, at: Date.now() };
      await until(() => {
        const count = frames().length;
        if (count !== settled.count) settled = { count, at: Date.now() };
        return (current() && Date.now() - settled.at >= 3_000) || exited !== null;
      }, 300_000, () => `${JSON.stringify(frames())}; ${m.detail()}`);
      expect(exited, m.detail()).toBeNull();
      expect(Atomics.load(m.stats, COMMITS), m.detail()).toBeGreaterThan(commitsBefore);
      // Input: the pointer moves back and forth over ScummVM's window, as
      // the browser session moves it (absolute positions in the 640x480
      // mode, web-libs/kandelo-session kernel-host.ts sendPointerAbs).
      // Sway tiles ScummVM to the right of Foot. Its launcher answers
      // pointer motion over it with a new frame, which Sway composites.
      const framesBeforeInput = frames().length;
      const pointAt = (x: number, y: number) => m.host.injectInputEventBatch([{ device: 1, ev_type: EV_ABS, code: ABS_X, value: x },
        { device: 1, ev_type: EV_ABS, code: ABS_Y, value: y }, { device: 1, ev_type: EV_SYN, code: SYN_REPORT, value: 0 }]);
      let step = 0;
      await until(() => {
        step++;
        pointAt(400 + (step % 8) * 25, 100 + (step % 5) * 60);
        return frames().slice(framesBeforeInput).some(frame => frame.composited);
      }, 120_000, () => `no composited frame after pointer motion: ${JSON.stringify(frames())}; ${m.detail()}`);
      // The client's fronts are kgpu BOs with executor storage of their own.
      expect(liveObjects(m), m.detail()).toBeGreaterThan(before);
      expect(m.err(), m.detail()).not.toMatch(/^kandelo-gl: /m);
      // client_exit_releases_dmabuf_bo: the engine dies holding its
      // buffers, one of them imported and sampled by Sway. (The wrapper
      // supervises the engine, so the engine itself is killed.) Once Sway
      // lets go of them, every object the GPU worker made while the
      // client ran is gone: the client's fronts' storage, its context's
      // objects and Sway's textures of its buffers. The one exception is
      // the backend's black texture of a target, a 1x1 (0, 0, 0, 255)
      // that an unbound unit samples, made once and shared by every
      // context for the worker's life (webgl2-backend.ts `blackTexture`).
      // The total is not compared with the count before the client came:
      // Sway lays Foot out again afterwards, and its new buffers and its
      // title text are new objects of Sway's own.
      const engine = (await m.host.enumProcs()).find(p => p.comm === 'scummvm' && p.pid !== client.pid);
      expect(engine, m.detail()).toBeDefined();
      const killedAt = Date.now();
      expect(await m.host.signalProcess(engine!.pid, SIGKILL)).toBe(true);
      await within(client.exit, 30_000, 'the ScummVM wrapper exit after its engine was killed');
      await traceCaughtUp(m, killedAt);
      const leaked = () => leftovers(m, clientStart, killedAt)
        .filter(object => !object.endsWith(': createTexture 1x1 0,0,0,255'));
      await until(() => leaked().length === 0, 60_000,
        () => `made while the client ran and still live: ${leaked().join(', ')}; ${m.detail()}`);
      expect(await m.host.getGpuStatus(), m.detail()).toMatchObject({ state: 'running', resets: 0 });
    } finally {
      await m.close();
    }
  }, 1_200_000);
});
