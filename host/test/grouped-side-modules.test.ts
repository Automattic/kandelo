// Grouped dlopen of any side module that has a translated variant (Rust GPU
// slice 7 Task 9, maintainer ruling on Open decision 3). The same C++ main
// executable runs ordinary and grouped against the same side module, and
// the two transcripts must agree: virtual calls and typeinfo across the
// boundary, calls through the shared table both ways, C++ exceptions both
// ways, thread-local storage across pthreads, fork with the module loaded,
// and dlclose followed by a fresh load. A side module without a variant
// loads ordinarily and fails grouped, before allocation, with a dlerror
// that names the boundary.
//
// The image is built as the shell composer builds one: ordinary files at
// their guest paths, and each grouped variant at
// sharedMemoryProgramPath(sha256(ordinary bytes)), produced by the SDK
// translator (`wasm32posix-shared-memory`, `--side-module` for a library).
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary, tryResolveBinary } from '../src/binary-resolver';
import { NodeKernelHost } from '../src/node-kernel-host';
import { sharedMemoryProgramPath } from '../src/shared-memory-program';
import { makeHostScratchTempRoot } from './centralized-test-helper';
import { stampFixtureAbiContract } from './support/compile-sdk-fixture';

const root = resolve(import.meta.dirname, '../..');
const fixtures = join(import.meta.dirname, 'fixtures');
const cxx = join(root, 'sdk/bin/wasm32posix-c++');
const cc = join(root, 'sdk/bin/wasm32posix-cc');
const instrument = join(root, 'scripts/run-wasm-fork-instrument.sh');
const translate = join(root, 'sdk/bin/wasm32posix-shared-memory');
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

/** libc++ is the libcxx package's, not the SDK sysroot's. */
function libcxxPrefix(): string {
  const host = execFileSync('rustc', ['-vV'], { encoding: 'utf8' }).match(/^host: (\S+)$/m)![1]!;
  const prefix = execFileSync('cargo', ['run', '-p', 'xtask', '--target', host, '--quiet', '--',
    'build-deps', '--arch', 'wasm32', 'path', 'libcxx'], { cwd: root, encoding: 'utf8' }).trim();
  if (!existsSync(join(prefix, 'lib/libc++.a'))) throw Error(`libcxx package at ${prefix} has no libc++.a`);
  return prefix;
}

const envImports = (path: string) => WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(path)))
  .filter(entry => entry.module === 'env' && entry.kind === 'function').map(entry => entry.name);
const exportsOf = (path: string) => new Set(WebAssembly.Module.exports(new WebAssembly.Module(readFileSync(path)))
  .map(entry => entry.name));

let build: string, image: Uint8Array;
const GUEST_MAIN = '/usr/bin/grouped-side-module';
const GUEST_LIB = '/usr/lib/libgrouped-side.so';
const GUEST_NO_VARIANT = '/usr/lib/libno-variant.so';

beforeAll(() => {
  build = makeHostScratchTempRoot('grouped-side-modules-');
  const libcxx = libcxxPrefix();
  const include = ['-I', join(libcxx, 'include/c++/v1'), '-I', fixtures];
  // The side module imports the main executable's classes. A module with a
  // catch handler links its own C++ runtime and unwinder: the Wasm unwinder's
  // landing-pad context is a thread-local variable, and a TLS relocation
  // cannot refer to another module (wasm-ld refuses
  // R_WASM_MEMORY_ADDR_TLS_SLEB against an undefined __wasm_lpad_context).
  // fork-dlopen-replay-e2e.test.ts builds its C++ side module the same way.
  const library = join(build, 'libgrouped-side.so');
  execFileSync(cxx, ['-shared', '-fPIC', '-O2', ...include, '-Wl,--export=__tls_base',
    join(fixtures, 'grouped-side-module-lib.cc'),
    join(libcxx, 'lib/libc++-pic.a'), join(libcxx, 'lib/libc++abi-pic.a'),
    '-o', `${library}.linked`], { cwd: root, stdio: 'pipe' });
  execFileSync('bash', [instrument, `${library}.linked`, '-o', library], { cwd: root, stdio: 'pipe' });
  const noVariant = join(build, 'libno-variant.so');
  writeFileSync(join(build, 'no-variant.c'), 'int no_variant(void) { return 1; }\n');
  execFileSync(cc, ['-shared', '-fPIC', '-O2', join(build, 'no-variant.c'), '-o', `${noVariant}.linked`],
    { cwd: root, stdio: 'pipe' });
  execFileSync('bash', [instrument, `${noVariant}.linked`, '-o', noVariant], { cwd: root, stdio: 'pipe' });
  // The program exports every symbol the side module imports, as ScummVM's
  // recipe does: --export-all, plus -u for members only the module uses.
  const main = join(build, 'main.wasm');
  const link = (undefinedSymbols: string[]) => execFileSync(cxx, ['-O2', ...include,
    join(fixtures, 'grouped-side-module-main.cc'), '-ldl', '-Wl,--export-all',
    ...undefinedSymbols.map(symbol => `-Wl,-u,${symbol}`),
    '-L', join(libcxx, 'lib'), '-lc++', '-lc++abi', '-o', `${main}.linked`], { cwd: root, stdio: 'pipe' });
  link([]);
  // The linked (not yet fork-instrumented) module's imports: the fork
  // runtime imports instrumentation adds are the instrumented program's.
  const missing = envImports(`${library}.linked`).filter(name => !exportsOf(`${main}.linked`).has(name));
  if (missing.length) link(missing);
  const stillMissing = envImports(`${library}.linked`).filter(name => !exportsOf(`${main}.linked`).has(name));
  expect(stillMissing, 'side-module imports the program cannot export').toEqual([]);
  execFileSync('bash', [instrument, `${main}.linked`, '-o', main], { cwd: root, stdio: 'pipe' });
  stampFixtureAbiContract(main);
  execFileSync(translate, [main, '-o', `${main}.grouped`], { cwd: root, stdio: 'pipe' });
  execFileSync(translate, ['--side-module', library, '-o', `${library}.grouped`], { cwd: root, stdio: 'pipe' });

  const fs = KandeloImageFs.create();
  try {
    for (const path of ['/tmp', '/usr', '/usr/bin', '/usr/lib']) fs.mkdir(path, path === '/tmp' ? 0o1777 : 0o755);
    for (const [guest, ordinary, grouped] of [
      [GUEST_MAIN, main, `${main}.grouped`],
      [GUEST_LIB, library, `${library}.grouped`],
      [GUEST_NO_VARIANT, noVariant, undefined],
    ] as const) {
      const bytes = new Uint8Array(readFileSync(ordinary));
      fs.writeFile(guest, bytes, 0o755);
      if (!grouped) continue;
      const variant = sharedMemoryProgramPath(sha256(bytes));
      ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf('/')));
      fs.writeFile(variant, new Uint8Array(readFileSync(grouped)), 0o755);
    }
    image = fs.saveImage();
  } finally { fs.reset(); }
}, 600_000);
afterAll(() => { if (build) rmSync(build, { recursive: true, force: true }); });

async function run(executionBackend: 'ordinary' | 'memory-group') {
  let stdout = '', stderr = '';
  const host = new NodeKernelHost({
    rootfsImage: await image, maxPages: 16384,
    experimentalMemoryGroup: { maximumPages: 16384 },
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
  });
  try {
    await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
    const { exit } = await host.spawnFromVfs(GUEST_MAIN, ['grouped-side-module', GUEST_LIB, GUEST_NO_VARIANT],
      { executionBackend });
    const status = await exit;
    return { status, stdout, stderr, groupUsage: await host.getMemoryGroupUsage() };
  } finally {
    await host.destroy();
  }
}

describe.skipIf(tryResolveBinary('kernel.wasm') === null)('grouped side modules', () => {
  it('grouped_dlopen_loads_any_translated_side_module', async () => {
    const ordinary = await run('ordinary');
    const grouped = await run('memory-group');
    const detail = JSON.stringify({ ordinary, grouped }, null, 1);
    expect(ordinary.status, detail).toBe(0);
    expect(grouped.status, detail).toBe(0);
    const lines = (text: string) => text.split('\n').filter(line => line && !line.startsWith('no-variant '));
    expect(lines(grouped.stdout), detail).toEqual(lines(ordinary.stdout));
    // Side-module thread-local storage is one block per process in both
    // backends: every pthread's instance of the module shares the parent's
    // __tls_base (docs/posix-status.md, "No musl DTV expansion for arbitrary
    // DSOs"). The grouped transcript matches the ordinary one above; per-thread
    // blocks are the separate case below.
    expect(lines(ordinary.stdout).filter(line => !line.startsWith('tls '))).toEqual([
      'vtable circle=12/circle square=9/square',
      'rtti side-circle=1 main-square=0',
      'callback 41',
      'side-throw caught side-five',
      'main-throw caught-in-side 31',
      'count parent=1',
      'child count=2 callback=9 area=3',
      'child status=0',
      'count after-fork=2',
      'dlclose 0',
      'reopen count=1 tls=7',
      'grouped-side-module PASS',
    ]);
  }, 300_000);

  // POSIX gives each thread its own instance of a thread-local object,
  // whichever module defines it. Both backends fail this today: the loader
  // keeps one TLS block per side module per process (the parent's
  // __tls_base, which every pthread Worker's instance replays), and no
  // thread runs __wasm_init_tls for its own block.
  it.fails('side_module_thread_local_is_per_thread (loader gap: one TLS block per side module per process)', async () => {
    for (const backend of ['ordinary', 'memory-group'] as const) {
      const result = await run(backend);
      expect(result.stdout, backend).toContain('tls main=11 t0=7->100 t1=7->200\n');
    }
  }, 300_000);

  it('grouped_dlopen_without_variant_fails_before_allocation', async () => {
    const ordinary = await run('ordinary');
    const grouped = await run('memory-group');
    expect(ordinary.stdout).toContain('no-variant loaded\n');
    expect(grouped.stdout).toContain(`no-variant ${GUEST_NO_VARIANT}: no grouped variant`);
    expect(grouped.stdout).toMatch(/: no grouped variant at \/usr\/libexec\/kandelo\/memory-group\/[0-9a-f]{64}\/program\.wasm \(wasm32posix-shared-memory --side-module\)\n/);
  }, 300_000);
});
