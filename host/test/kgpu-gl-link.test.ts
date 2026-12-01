// The Rust GL driver's toolchain contract on Node: an ordinary SDK-built C
// program (programs/kgpu-gl-link.c) links local-binaries/libkandelo_gl.a,
// passes fork instrumentation and the memory-group conversion, and runs
// grouped on the real kernel, with and without a renderer. The driver
// archive is built by crates/kandelo-gl/build-archive.sh; it is not part of
// the sysroot yet. Packages link it through the kandelo-gl package, the
// private-sysroot helper (scripts/kandelo-gl-sysroot.sh) and the shared
// import check (scripts/check-kgpu-gl-imports.py), tested at the end (Rust
// GPU slice 6, ruling H1).
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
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
    // EGL_NOT_INITIALIZED (0x3001) with one diagnostic naming the boundary
    // (Rust GPU slice 6, ruling H2).
    const r = await run('null');
    expect(r.stderr).toBe('kandelo-gl: eglInitialize: this machine has no GPU renderer (ENODEV)\n');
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

/** Run xtask as the package scripts do (WASM_POSIX_XTASK_BIN, or Cargo). */
function xtask(args: string[]): string {
  const own = process.env.WASM_POSIX_XTASK_BIN;
  const target = own ? undefined
    : execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(/^host: (.+)$/m)![1];
  return execFileSync(own ?? 'cargo', [...(own ? [] : ['run', '-p', 'xtask', '--target', target!, '--quiet', '--']), ...args],
    { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], maxBuffer: 64 * 1024 * 1024 }).trim();
}

let glPackageLib: string | undefined;
/** The kandelo-gl package's lib directory, resolved through the normal
 * resolver as scripts/build-programs.sh resolves its libraries. */
function kandeloGlLib(): string {
  if (!glPackageLib) {
    xtask(['build-deps', '--arch', 'wasm32', 'resolve', 'kandelo-gl']);
    glPackageLib = join(xtask(['build-deps', '--arch', 'wasm32', 'path', 'kandelo-gl']).split('\n').pop()!, 'lib');
  }
  return glPackageLib;
}

const sha256 = (path: string) => createHash('sha256').update(readFileSync(path)).digest('hex');

/** The size of a module's code section (id 10). */
function codeSectionSize(bytes: Uint8Array): number {
  const leb = (at: number): [number, number] => {
    let value = 0, shift = 0, byte;
    do { byte = bytes[at++]; value += (byte & 0x7f) * 2 ** shift; shift += 7; } while (byte & 0x80);
    return [value, at];
  };
  for (let at = 8; at < bytes.length;) {
    const id = bytes[at];
    const [size, body] = leb(at + 1);
    if (id === 10) return size;
    at = body + size;
  }
  throw Error('no code section');
}

/** A module whose import section holds `imports`, each a () -> () function. */
function moduleWithImports(imports: [string, string][]): Uint8Array {
  const leb = (n: number) => { const out: number[] = []; do { let b = n & 0x7f; n >>>= 7; if (n) b |= 0x80; out.push(b); } while (n); return out; };
  const str = (s: string) => { const b = [...new TextEncoder().encode(s)]; return [...leb(b.length), ...b]; };
  const section = (id: number, body: number[]) => [id, ...leb(body.length), ...body];
  return Uint8Array.from([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    ...section(1, [1, 0x60, 0, 0]),
    ...section(2, [...leb(imports.length), ...imports.flatMap(([m, f]) => [...str(m), ...str(f), 0, 0])])]);
}

describe('kandelo-gl package (slice 6 H1)', () => {
  it('links_once_with_both_names', () => {
    // The package publishes one archive under both names. Linked by both
    // names, in either order, a program takes every member from one copy:
    // no duplicate symbol, and the same code as naming one archive.
    const lib = kandeloGlLib();
    const egl = join(lib, 'libEGL.a'), gles = join(lib, 'libGLESv2.a');
    expect(sha256(egl)).toBe(sha256(gles));
    const source = fileURLToPath(new URL('./fixtures/kgpu-gl-both-names.c', import.meta.url));
    const link = (name: string, archives: string[]) => {
      const out = join(directory, `both-names-${name}.wasm`);
      const r = spawnSync(join(root, 'sdk/bin/wasm32posix-cc'), [source, '-O2', ...archives, '-o', out],
        { cwd: root, encoding: 'utf8' });
      expect(r.status, r.stderr).toBe(0);
      expect(r.stderr).not.toMatch(/duplicate symbol/i);
      return codeSectionSize(readFileSync(out));
    };
    const once = link('once', [egl]);
    expect(link('gles-egl', [gles, egl])).toBe(once);
    expect(link('egl-gles', [egl, gles])).toBe(once);
  }, 600_000);

  const useHelper = (env: Record<string, string>) => spawnSync('bash', ['-c',
    'set -euo pipefail; source "$1/scripts/package-build-roots.sh"; source "$1/scripts/kandelo-gl-sysroot.sh"; '
    + 'kandelo_package_use_kandelo_gl helper-test; printf "%s\\n" "$WASM_POSIX_SYSROOT"', 'bash', root],
    { encoding: 'utf8', env: { ...process.env, ...env } });

  it('helper_removes_old_stack_archives', () => {
    // The private sysroot's libEGL.a and libGLESv2.a are byte-identical to
    // the package's; the SDK sysroot's own old-stack archives are untouched.
    const lib = kandeloGlLib();
    const sdk = ['libEGL.a', 'libGLESv2.a'].map(name => join(root, 'sysroot/lib', name));
    const before = sdk.map(sha256);
    const work = realpathSync(mkdtempSync(join(directory, 'helper-work-')));
    const r = useHelper({ WASM_POSIX_DEP_WORK_DIR: work, WASM_POSIX_DEP_KANDELO_GL_DIR: dirname(lib) });
    expect(r.status, r.stderr).toBe(0);
    const sysroot = r.stdout.trim();
    expect(sysroot.startsWith(`${work}/`), sysroot).toBe(true);
    for (const name of ['libEGL.a', 'libGLESv2.a']) {
      expect(sha256(join(sysroot, 'lib', name))).toBe(sha256(join(lib, name)));
    }
    expect(existsSync(join(sysroot, 'lib/libc.a'))).toBe(true);
    expect(sdk.map(sha256)).toEqual(before);
    expect(before).not.toContain(sha256(join(lib, 'libEGL.a')));
    // Without the dependency the helper refuses, naming it.
    const refused = useHelper({ WASM_POSIX_DEP_WORK_DIR: work, WASM_POSIX_DEP_KANDELO_GL_DIR: '' });
    expect(refused.status).toBe(2);
    expect(refused.stderr).toMatch(/must depend on kandelo-gl/);
  }, 600_000);

  it('import_check_refuses', () => {
    const check = (name: string, imports: [string, string][], args: string[] = []) => {
      const path = join(directory, `imports-${name}.wasm`);
      writeFileSync(path, moduleWithImports(imports));
      return spawnSync('python3', [join(root, 'scripts/check-kgpu-gl-imports.py'), ...args, path], { encoding: 'utf8' });
    };
    const v2: [string, string] = ['kandelo.kgpu.v2', '__kandelo_kgpu_v2'];
    const ordinary: [string, string][] = [['kernel', 'kernel_syscall'], ['kandelo.stat-cache.v1', 'lookup']];
    // Controls: the driver's one import beside an ordinary program's and a
    // registered non-kgpu extension passes, and so does the real grouped
    // link from beforeAll (whose memory is the memory group's).
    expect(check('accepted', [...ordinary, v2]).status).toBe(0);
    const linkedPath = join(directory, 'kgpu-gl-link.wasm');
    writeFileSync(linkedPath, linked);
    const real = spawnSync('python3', [join(root, 'scripts/check-kgpu-gl-imports.py'), linkedPath], { encoding: 'utf8' });
    expect(real.status, real.stderr).toBe(0);
    expect(real.stdout).toMatch(/GPU only through kandelo\.kgpu\.v2/);
    // The four refusals, each named.
    const cases: [string, [string, string][], RegExp][] = [
      ['kgpu-v1', [...ordinary, ['kandelo.kgpu.v1', '__kandelo_kgpu_v1']], /kandelo\.kgpu\.v1/],
      ['gl-env', [...ordinary, v2, ['env', 'glClear']], /env\.glClear/],
      ['unregistered', [...ordinary, v2, ['kandelo.example.v1', 'call']], /kandelo\.example\.v1/],
      ['no-kgpu', ordinary, /expected only kandelo\.kgpu\.v2\.__kandelo_kgpu_v2/],
    ];
    for (const [name, imports, reason] of cases) {
      const r = check(name, imports);
      expect(r.status, name).toBe(1);
      expect(r.stderr, name).toMatch(reason);
    }
    // --no-gpu (freeciv-server): no kgpu import at all.
    expect(check('no-gpu-ok', ordinary, ['--no-gpu']).status).toBe(0);
    const gpu = check('no-gpu-refused', [...ordinary, v2], ['--no-gpu']);
    expect(gpu.status).toBe(1);
    expect(gpu.stderr).toMatch(/kandelo\.kgpu\.v2/);
  });

  it('import_check_reports_truncated_modules', () => {
    // A module cut short anywhere is "not a WebAssembly module" (exit 2,
    // one line), never a traceback that exits 1 like a refusal (Task 1
    // review M1): inside an import's kind byte, inside a name, and a
    // section whose size runs past the end.
    const whole = moduleWithImports([['kernel', 'kernel_syscall'], ['kandelo.kgpu.v2', '__kandelo_kgpu_v2']]);
    // An import section whose declared size matches the bytes present, so
    // only the name and kind-byte guards can catch the cut (Task 2 review
    // m2): one import whose field name claims 10 bytes and has 3, and one
    // whose name is whole and whose kind byte is missing.
    const header = whole.subarray(0, 8);
    const typeSection = [1, 4, 1, 0x60, 0, 0];
    const str = (s: string) => [s.length, ...new TextEncoder().encode(s)];
    const imports = (body: number[]) => Uint8Array.from([...header, ...typeSection, 2, body.length, ...body]);
    const cuts: [string, Uint8Array][] = [
      ['kind', whole.subarray(0, whole.length - 2)],
      ['name', whole.subarray(0, whole.length - 6)],
      ['section', Uint8Array.from([...whole.subarray(0, 8), 2, 0x7f, 1])],
      ['name-guard', imports([1, ...str('env'), 10, 0x61, 0x62, 0x63])],
      ['kind-guard', imports([1, ...str('env'), ...str('f')])],
    ];
    for (const [name, bytes] of cuts) {
      const path = join(directory, `truncated-${name}.wasm`);
      writeFileSync(path, bytes);
      const r = spawnSync('python3', [join(root, 'scripts/check-kgpu-gl-imports.py'), path], { encoding: 'utf8' });
      expect(r.status, `${name}: ${r.stderr}`).toBe(2);
      expect(r.stderr, name).toMatch(/cannot check imports: /);
      if (name === 'name-guard') expect(r.stderr).toMatch(/truncated name/);
      if (name === 'kind-guard') expect(r.stderr).toMatch(/truncated module/);
      expect(r.stderr, name).not.toMatch(/Traceback/);
    }
  });

  it('links_by_name_through_the_helper', () => {
    // A recipe's ordinary link line, -lGLESv2 -lEGL with no archive path,
    // in the helper's private sysroot (Task 1 review M4): each name
    // resolves to the package's archive, so the program links with no
    // GL or EGL import and the same code as naming the archive once.
    const lib = kandeloGlLib();
    const work = realpathSync(mkdtempSync(join(directory, 'by-name-work-')));
    const helper = useHelper({ WASM_POSIX_DEP_WORK_DIR: work, WASM_POSIX_DEP_KANDELO_GL_DIR: dirname(lib) });
    expect(helper.status, helper.stderr).toBe(0);
    const sysroot = helper.stdout.trim();
    const source = fileURLToPath(new URL('./fixtures/kgpu-gl-both-names.c', import.meta.url));
    const link = (name: string, args: string[], env: Record<string, string> = {}) => {
      const out = join(directory, `by-name-${name}.wasm`);
      const r = spawnSync(join(root, 'sdk/bin/wasm32posix-cc'), [source, '-O2', ...args, '-o', out],
        { cwd: root, encoding: 'utf8', env: { ...process.env, ...env } });
      expect(r.status, r.stderr).toBe(0);
      expect(r.stderr).not.toMatch(/duplicate symbol/i);
      return out;
    };
    const once = codeSectionSize(readFileSync(link('archive', [join(lib, 'libEGL.a')])));
    for (const order of [['-lGLESv2', '-lEGL'], ['-lEGL', '-lGLESv2']]) {
      const out = link(order.join(''), order, { WASM_POSIX_SYSROOT: sysroot });
      expect(codeSectionSize(readFileSync(out)), order.join(' ')).toBe(once);
      const check = spawnSync('python3', [join(root, 'scripts/check-kgpu-gl-imports.py'), out], { encoding: 'utf8' });
      expect(check.status, check.stderr).toBe(0);
    }
  }, 600_000);
});
