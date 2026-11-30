// The Rust GL driver's toolchain contract on Node: an ordinary SDK-built C
// program (programs/kgpu-gl-link.c) links local-binaries/libkandelo_gl.a,
// passes fork instrumentation and the memory-group conversion, and runs
// grouped on the real kernel, with and without a renderer. The driver
// archive is built by crates/kandelo-gl/build-archive.sh; it is not part of
// the sysroot yet.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { Worker } from 'node:worker_threads';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { resolveBinary } from '../src/binary-resolver';
import { compileSdkFixture } from './support/compile-sdk-fixture';
import { assertFreshGpuExecutor } from './support/kgpu-executor-fresh';

const root = resolve(import.meta.dirname, '../..');
const archive = join(root, 'local-binaries/libkandelo_gl.a');
const shared = fileURLToPath(new URL('../../sdk/bin/wasm32posix-shared-memory', import.meta.url));
const KGPU_IMPORT = 'kandelo.kgpu.v2.__kandelo_kgpu_v2';
let directory: string, image: string, linked: Uint8Array, control: Uint8Array, stack: Uint8Array, program: Uint8Array;

/** Build `source` the normal way (SDK, fork instrumentation, ABI stamp)
 * and convert it to a memory-group module. */
function grouped(source: URL, linkArgs: string[]): Uint8Array {
  const fixture = compileSdkFixture(source, linkArgs, { forkInstrument: true });
  try {
    const out = fixture.programPath + '.grouped.wasm';
    execFileSync(shared, [fixture.programPath, '-o', out], { stdio: 'pipe' });
    return new Uint8Array(readFileSync(out));
  } finally { fixture.cleanup(); }
}

beforeAll(async () => {
  assertFreshGpuExecutor(root);
  if (!existsSync(archive)) {
    throw Error(`${archive} is missing; build it with scripts/dev-shell.sh bash crates/kandelo-gl/build-archive.sh`);
  }
  mkdirSync(join(root, '.scratch'), { recursive: true });
  directory = mkdtempSync(join(root, '.scratch/kgpu-gl-link-'));
  linked = grouped(new URL('../../programs/kgpu-gl-link.c', import.meta.url), [archive]);
  stack = grouped(new URL('./fixtures/kgpu-gl-stack.c', import.meta.url), [archive]);
  program = grouped(new URL('./fixtures/kgpu-gl-program.c', import.meta.url), [archive]);
  // The control prints the same line without the driver, so its imports
  // are exactly what an ordinary program needs from the host.
  const controlSource = join(directory, 'control.c');
  writeFileSync(controlSource, '#include <stdio.h>\nint main(void) { printf("egl error 0x%x\\n", 0x3000u); return 0; }\n');
  control = grouped(pathToFileURL(controlSource), []);
  const fs = KandeloImageFs.create();
  try {
    fs.mkdir('/tmp', 0o1777); fs.mkdir('/bin', 0o755);
    fs.writeFile('/bin/kgpu-gl-link', linked, 0o755);
    fs.writeFile('/bin/kgpu-gl-stack', stack, 0o755);
    fs.writeFile('/bin/kgpu-gl-program', program, 0o755);
    image = join(directory, 'rootfs.vfs');
    writeFileSync(image, await fs.saveImage());
  } finally { fs.reset(); }
}, 300_000);
afterAll(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

const importNames = (bytes: Uint8Array) =>
  WebAssembly.Module.imports(new WebAssembly.Module(bytes)).map(i => `${i.module}.${i.name}`);

/** Run the linked program grouped on Node through the real kernel, GPU
 * host and executor; `webgl2` gives the GPU worker the WebGL 2 test double
 * as an embedder would, `null` leaves the machine without a renderer. */
async function run(renderer: 'webgl2' | 'null', program = '/bin/kgpu-gl-link'): Promise<any> {
  const registration = new URL('../node_modules/tsx/dist/esm/api/index.mjs', import.meta.url).href;
  const entry = new URL('./fixtures/kgpu-host-worker.ts', import.meta.url).href;
  const worker = new Worker(`import{register}from ${JSON.stringify(registration)};register();await import(${JSON.stringify(entry)});`, {
    eval: true,
    workerData: {
      scenario: 'run', program, renderer, image,
      kernel: resolveBinary('kernel.wasm'),
      webgl2Factory: new URL('./support/kgpu-webgl2-double.ts', import.meta.url).href,
    },
  });
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const r: any = await new Promise((yes, no) => {
      timer = setTimeout(() => no(Error('kernel Worker deadline')), 150_000);
      worker.once('message', yes);
      worker.once('error', no);
      worker.once('exit', code => no(Error(`worker exit ${code}`)));
    });
    expect(r.failure, `${r.failure}\n${r.stack}`).toBeUndefined();
    expect(r.fatal).toBeUndefined();
    return r;
  } finally {
    clearTimeout(timer);
    await worker.terminate();
  }
}

describe('kandelo-gl link', () => {
  it('initializes EGL through kgpu with a renderer', async () => {
    const r = await run('webgl2');
    expect(r.stderr).toBe('');
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toBe('egl error 0x3000\ninitialize 1 error 0x3000\nversion 1.5\n');
  }, 240_000);

  it('answers EGL_NOT_INITIALIZED without a renderer', async () => {
    // kgpu context creation answers -ENODEV; the driver reports it as
    // EGL_NOT_INITIALIZED (0x3001) and writes no diagnostic.
    const r = await run('null');
    expect(r.stderr).toBe('');
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toBe('egl error 0x3000\ninitialize 0 error 0x3001\n');
  }, 240_000);

  it('compiles the GLSL front end\'s worst cases on a default-size pthread', async () => {
    // host/test/fixtures/kgpu-gl-stack.c: the nesting limit, long operator
    // and else-if chains, deep call chains and nested structures, compiled
    // on a pthread with musl's default 128 KiB stack, whose unused part is
    // painted so the deepest byte the compiles touched can be found.
    const r = await run('webgl2', '/bin/kgpu-gl-stack');
    expect(r.stderr).toBe('');
    expect(r.code, r.stdout).toBe(0);
    const used = /stack used (\d+) of (\d+)/.exec(r.stdout);
    expect(used, r.stdout).not.toBeNull();
    // musl sizes a default thread's stack as 128 KiB plus the program's
    // TLS; the compiles must fit the 128 KiB alone.
    expect(Number(used![2]), r.stdout).toBeGreaterThanOrEqual(128 * 1024);
    expect(Number(used![1]), r.stdout).toBeLessThan(128 * 1024);
  }, 240_000);

  it('creates, links and uses a program in the GPU worker without a draw', async () => {
    // host/test/fixtures/kgpu-gl-program.c (slice 4b Task 2): the emitted
    // GLSL ES 3.00 program reaches the WebGL 2 double, which compiles and
    // links it with glslang; the submissions only submit, and glFinish's
    // wait would report a refused program as a lost context on stderr.
    const r = await run('webgl2', '/bin/kgpu-gl-program');
    expect(r.stderr).toBe('');
    expect(r.code, r.stdout).toBe(0);
    expect(r.stdout).toBe('derivatives 1\nuniforms 1\nlinked 1 error 0x0\n');
  }, 240_000);

  it('v2_import_links_without_allowance', () => {
    // Review I5: the driver names the kgpu.v2 import's module itself, so
    // wasm-ld takes it with the SDK's link allowance unchanged; adding v2
    // there would re-key every package (libc/glue is a build input of all).
    // The record says v2 has no allowance, and the allowance the SDK
    // links with holds v1 but not v2.
    const spec = JSON.parse(readFileSync(join(root, 'abi/program-extensions.json'), 'utf8')) as
      { extensions: { module: string; linkAllowance?: boolean }[] };
    expect(spec.extensions.find(e => e.module === 'kandelo.kgpu.v2')?.linkAllowance).toBe(false);
    const allowance = readFileSync(join(root, 'libc/glue/kandelo-link-imports.txt'), 'utf8').split('\n');
    expect(allowance).toContain('__kandelo_kgpu_v1');
    expect(allowance).not.toContain('__kandelo_kgpu_v2');
    // Control (Task 4 review M7): the same entry point without its import
    // module is undefined at the link, so the allowance really does not
    // cover it.
    let refusal = '';
    try {
      compileSdkFixture(new URL('./fixtures/kgpu-v2-unqualified.c', import.meta.url)).cleanup();
    } catch (error) {
      refusal = String((error as { stderr?: Buffer }).stderr ?? error);
    }
    expect(refusal).toMatch(/undefined symbol: __kandelo_kgpu_v2/);
    // The driver's link succeeded (beforeAll) with no undefined symbol, and
    // the one GPU import is the module-qualified v2 entry point.
    expect(importNames(linked).filter(name => /kgpu/.test(name))).toEqual([KGPU_IMPORT]);
  });

  it('links_without_libgbm', () => {
    // Slice 5 ruling G12: libgbm's window hooks are extern_weak in the
    // driver, so a surfaceless program that links no libgbm links with no
    // unresolved symbol (beforeAll), and neither a hook nor a GOT entry
    // for one becomes an import: its imports are an ordinary program's
    // and the kgpu extension.
    const names = importNames(linked);
    expect(names.filter(name => /_wpk_|GOT\./.test(name))).toEqual([]);
    const ordinary = new Set(importNames(control));
    expect(names.filter(name => !ordinary.has(name))).toEqual([KGPU_IMPORT]);
  });

  it('gbm_frame_layout_matches_c', () => {
    // Review M5: the driver's mirrors of wpk_gbm_frame and the retirement
    // capsule have gbm_window.h's wasm32 layout; the fixture's static
    // asserts state the numbers the driver asserts, so it compiles only
    // if they agree.
    compileSdkFixture(new URL('./fixtures/kgpu-gbm-frame-layout.c', import.meta.url),
      [`-I${join(root, 'libc/glue')}`]).cleanup();
  });

  it('links_without_libwayland', () => {
    // Slice 5 Task 10, ruling G12: libwayland-egl's and libwayland-client's
    // hooks and client calls, and wl_callback_interface, are extern_weak
    // too, so the same surfaceless program links with none of them
    // defined and imports none of them.
    expect(importNames(linked).filter(name => /\.(_wpk_wl|wl_)/.test(name))).toEqual([]);
  });

  it('wlegl_frame_layout_matches_c', () => {
    // Review M5: the driver's mirror of wpk_wlegl_frame (no format or
    // pitch, unlike wpk_gbm_frame) and the wl_egl_window field it reads.
    compileSdkFixture(new URL('./fixtures/kgpu-wlegl-frame-layout.c', import.meta.url),
      [`-I${join(root, 'libc/glue')}`]).cleanup();
  });

  it('adds no import beyond an ordinary program and the kgpu extension', () => {
    expect(WebAssembly.validate(linked)).toBe(true);
    // The conversion replaces env.memory with the memory group's memory;
    // the driver must not bring a memory of its own.
    const memories = (bytes: Uint8Array) => WebAssembly.Module.imports(new WebAssembly.Module(bytes))
      .filter(i => i.kind === 'memory').map(i => `${i.module}.${i.name}`);
    expect(memories(linked)).toEqual(['kandelo.memory-group.v3.memory']);
    expect(memories(control)).toEqual(memories(linked));
    const ordinary = new Set(importNames(control));
    const extra = importNames(linked).filter(name => !ordinary.has(name));
    // eglInitialize's device probe keeps the real kgpu path in the link.
    expect(extra).toEqual([KGPU_IMPORT]);
    // The driver defines its entry points; none may become a host import.
    expect(importNames(linked).filter(name => /\.egl|\.gl[A-Z]/.test(name))).toEqual([]);
  });
});
