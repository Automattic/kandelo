// Grouped dlopen of any side module that has a translated variant (Rust GPU
// slice 7 Task 9, maintainer ruling on Open decision 3). The same C++ main
// executable runs ordinary and grouped against the same side module, and
// the two transcripts must agree: virtual calls across the boundary,
// typeinfo both ways (the side module casts the executable's objects; the
// executable casts a side-module class derived from its own Rect), calls
// through the shared table both ways, C++ exceptions both
// ways, thread-local storage across pthreads, fork with the module loaded,
// and dlclose followed by a fresh load. A side module without a variant
// loads ordinarily and fails grouped with a dlerror that names the boundary;
// a repeated refusal keeps no group page, while a fresh load of the
// translated module, measured the same way, allocates.
//
// The image is built as the shell composer builds one: ordinary files at
// their guest paths, stamped, and each grouped variant at
// sharedMemoryProgramPath(sha256(stamped bytes)), produced by the SDK
// translator (`wasm32-kandelo-shared-memory`, `--side-module` for a library).
//
// The kernel admits each variant before the loader instantiates it
// (runtime_core::side_module_variant, Task 9 review I1): the variant's
// recorded source digest names the bytes dlopen read, and it is a regular
// file at its content address with no symbolic link on the way. The
// refusal cases plant a variant that names other bytes, reach a variant
// through a symbolic link, and dlopen bytes that are already translated.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { KandeloImageFs } from '../../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary, tryResolveBinary } from '../src/shared/binary-resolver';
import { NodeComputer, internals } from '../src/owner/node/computer';
import { sharedMemoryProgramPath } from '../src/program/shared-memory-program';
import { makeHostScratchTempRoot } from './centralized-test-helper';
import { packagePrefixForBinary } from './package-prefix';
import { stampFixtureAbiContract } from './support/compile-sdk-fixture';
import { programProvidedSymbols } from './support/program-provided-symbols';
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from './support/memory-group';

const root = resolve(import.meta.dirname, '../..');
const fixtures = join(import.meta.dirname, 'fixtures');
const cxx = join(root, 'sdk/bin/wasm32-kandelo-c++');
const cc = join(root, 'sdk/bin/wasm32-kandelo-cc');
const instrument = join(root, 'scripts/run-wasm-fork-instrument.sh');
const translate = join(root, 'sdk/bin/wasm32-kandelo-shared-memory');
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

const kernelPath = tryResolveBinary('kernel.wasm');

const envImports = (path: string) => WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(path)))
  .filter(entry => entry.module === 'env' && entry.kind === 'function').map(entry => entry.name);
// A linked executable provides side-module symbols as exports or, for those
// only --export-all selects, as rows of its dynamic symbol index.
const providedBy = (path: string) => programProvidedSymbols(readFileSync(path));

let build: string, image: Uint8Array;

/** `bytes` (a Wasm module) without its custom sections named `name`. */
function withoutCustomSection(bytes: Uint8Array, name: string): Uint8Array {
  const leb = (at: number): [number, number] => {
    let value = 0, shift = 0, offset = at;
    for (;;) {
      const byte = bytes[offset++]!;
      value += (byte & 0x7f) * 2 ** shift;
      shift += 7;
      if (!(byte & 0x80)) return [value, offset];
    }
  };
  const kept: Uint8Array[] = [bytes.subarray(0, 8)];
  let offset = 8, removed = 0;
  while (offset < bytes.length) {
    const start = offset;
    const id = bytes[offset++]!;
    const [size, payload] = leb(offset);
    offset = payload + size;
    if (id === 0) {
      const [length, text] = leb(payload);
      if (new TextDecoder().decode(bytes.subarray(text, text + length)) === name) { removed++; continue; }
    }
    kept.push(bytes.subarray(start, offset));
  }
  if (!removed) throw new Error(`no ${name} section to remove`);
  return Buffer.concat(kept);
}
/** `bytes` with another digest in its section `kandelo.abi.contract`. */
function withOtherContract(bytes: Uint8Array): Uint8Array {
  const [own] = WebAssembly.Module.customSections(new WebAssembly.Module(new Uint8Array(bytes)), 'kandelo.abi.contract');
  const other = Buffer.from(bytes), at = other.indexOf(Buffer.from(own!));
  other.fill(2, at, at + own!.byteLength);
  return new Uint8Array(other);
}
const GUEST_MAIN = '/usr/bin/grouped-side-module';
const GUEST_LIB = '/usr/lib/libgrouped-side.so';
const GUEST_NO_VARIANT = '/usr/lib/libno-variant.so';
const GUEST_UNSTAMPED = '/usr/lib/libunstamped.so';
/** Of an earlier step of this ABI: its digest and its variant's differ from the kernel's, and nothing else does. */
const GUEST_OTHER_CONTRACT = '/usr/lib/libother-contract.so';
const GUEST_PLANTED = '/usr/lib/libplanted.so';
const GUEST_SYMLINKED = '/usr/lib/libsymlinked.so';
const GUEST_SYMLINKED_DIR = '/usr/lib/libsymlinked-dir.so';
const GUEST_PRE_GROUPED = '/usr/lib/libpre-grouped.so';
const GUEST_NO_DYLINK_VARIANT = '/usr/lib/libno-dylink-variant.so';

beforeAll(() => {
  if (kernelPath === null) return;
  const libcxx = packagePrefixForBinary('libcxx', kernelPath);
  if (!existsSync(join(libcxx, 'lib/libc++.a'))) throw new Error(`libcxx package at ${libcxx} has no libc++.a`);
  build = makeHostScratchTempRoot('grouped-side-modules-');
  const include = ['-I', join(libcxx, 'include/c++/v1'), '-I', fixtures];
  // The side module imports the main executable's classes. A module with a
  // catch handler links its own C++ runtime and unwinder: the Wasm unwinder's
  // landing-pad context is a thread-local variable, which wasm-ld could not
  // reach in another module when this was written.
  // fork-dlopen-replay-e2e.test.ts builds its C++ side module the same way.
  const library = join(build, 'libgrouped-side.so');
  execFileSync(cxx, ['-shared', '-fPIC', '-O2', ...include, '-Wl,--export=__tls_base',
    join(fixtures, 'grouped-side-module-lib.cc'),
    join(libcxx, 'lib/libc++-pic.a'), join(libcxx, 'lib/libc++abi-pic.a'),
    '-o', `${library}.linked`], { cwd: root, stdio: 'pipe' });
  execFileSync('bash', [instrument, `${library}.linked`, '-o', library], { cwd: root, stdio: 'pipe' });
  // The SDK stamps what it links, so the unstamped copy has to be made.
  writeFileSync(`${library}.unstamped`, withoutCustomSection(readFileSync(library), 'kandelo.abi.contract'));
  const cLibrary = (stem: string, value: number) => {
    const path = join(build, `${stem}.so`);
    writeFileSync(join(build, `${stem}.c`), `int ${stem.replace(/-/g, '_')}(void) { return ${value}; }\n`);
    execFileSync(cc, ['-shared', '-fPIC', '-O2', join(build, `${stem}.c`), '-o', `${path}.linked`],
      { cwd: root, stdio: 'pipe' });
    execFileSync('bash', [instrument, `${path}.linked`, '-o', path], { cwd: root, stdio: 'pipe' });
    return path;
  };
  const noVariant = cLibrary('libno-variant', 1);
  const planted = cLibrary('libplanted', 2);
  const symlinked = cLibrary('libsymlinked', 3);
  const symlinkedDir = cLibrary('libsymlinked-dir', 4);
  const noDylinkVariant = cLibrary('libno-dylink-variant', 5);
  execFileSync(translate, ['--side-module', noDylinkVariant, '-o', `${noDylinkVariant}.grouped`],
    { cwd: root, stdio: 'pipe' });
  for (const path of [symlinked, symlinkedDir]) {
    execFileSync(translate, ['--side-module', path, '-o', `${path}.grouped`], { cwd: root, stdio: 'pipe' });
  }
  // The program provides every symbol the side module imports, as ScummVM's
  // recipe does: --export-all, plus -u for members only the module uses.
  const main = join(build, 'main.wasm');
  const link = (undefinedSymbols: string[]) => execFileSync(cxx, ['-O2', ...include,
    join(fixtures, 'grouped-side-module-main.cc'), '-ldl', '-Wl,--export-all',
    ...undefinedSymbols.map(symbol => `-Wl,-u,${symbol}`),
    '-L', join(libcxx, 'lib'), '-lc++', '-lc++abi', '-o', `${main}.linked`], { cwd: root, stdio: 'pipe' });
  link([]);
  // The linked (not yet fork-instrumented) module's imports: the fork
  // runtime imports instrumentation adds are the instrumented program's.
  const missing = envImports(`${library}.linked`).filter(name => !providedBy(`${main}.linked`).has(name));
  if (missing.length) link(missing);
  const stillMissing = envImports(`${library}.linked`).filter(name => !providedBy(`${main}.linked`).has(name));
  expect(stillMissing, 'side-module imports the program does not provide').toEqual([]);
  execFileSync('bash', [instrument, `${main}.linked`, '-o', main], { cwd: root, stdio: 'pipe' });
  stampFixtureAbiContract(main);
  execFileSync(translate, [main, '-o', `${main}.grouped`], { cwd: root, stdio: 'pipe' });
  execFileSync(translate, ['--side-module', library, '-o', `${library}.grouped`], { cwd: root, stdio: 'pipe' });

  const fs = KandeloImageFs.create();
  try {
    for (const path of ['/tmp', '/usr', '/usr/bin', '/usr/lib']) fs.mkdir(path, path === '/tmp' ? 0o1777 : 0o755);
    const install = (guest: string, ordinary: string, variantBytes?: Uint8Array) => {
      const bytes = new Uint8Array(readFileSync(ordinary));
      fs.writeFile(guest, bytes, 0o755);
      if (!variantBytes) return bytes;
      const variant = sharedMemoryProgramPath(sha256(bytes));
      ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf('/')));
      fs.writeFile(variant, variantBytes, 0o755);
      return bytes;
    };
    const read = (path: string) => new Uint8Array(readFileSync(path));
    install(GUEST_MAIN, main, read(`${main}.grouped`));
    install(GUEST_LIB, library, read(`${library}.grouped`));
    install(GUEST_NO_VARIANT, noVariant);
    install(GUEST_UNSTAMPED, `${library}.unstamped`);
    writeFileSync(`${library}.other`, withOtherContract(readFileSync(library)));
    const variantOfOther = Buffer.from(withOtherContract(read(`${library}.grouped`)));
    const source = variantOfOther.indexOf(sha256(read(library)));
    expect(source, 'the variant names its source').toBeGreaterThan(0);
    variantOfOther.write(sha256(read(`${library}.other`)), source);
    install(GUEST_OTHER_CONTRACT, `${library}.other`, new Uint8Array(variantOfOther));
    // Another library's variant planted at this library's content address.
    install(GUEST_PLANTED, planted, read(`${library}.grouped`));
    // A valid variant, reached through a symbolic link.
    const symlinkedBytes = install(GUEST_SYMLINKED, symlinked);
    fs.writeFile('/usr/lib/symlinked-variant.wasm', read(`${symlinked}.grouped`), 0o755);
    const linkPath = sharedMemoryProgramPath(sha256(symlinkedBytes));
    ensureDirRecursive(fs, linkPath.slice(0, linkPath.lastIndexOf('/')));
    fs.symlink('/usr/lib/symlinked-variant.wasm', linkPath);
    // A valid variant whose content-address directory is a symbolic link:
    // open follows it, and the kernel's admission refuses it.
    const dirBytes = install(GUEST_SYMLINKED_DIR, symlinkedDir);
    fs.mkdir('/usr/lib/variant-dir', 0o755);
    fs.writeFile('/usr/lib/variant-dir/program.wasm', read(`${symlinkedDir}.grouped`), 0o755);
    const dirLink = sharedMemoryProgramPath(sha256(dirBytes));
    fs.symlink('/usr/lib/variant-dir', dirLink.slice(0, dirLink.lastIndexOf('/')));
    // The library's own variant without its dylink.0 section: the right
    // source digest, layout and ABI, so only the kernel's dylink.0
    // requirement can refuse it, as it refuses a program's grouped image
    // (review 9h M8).
    install(GUEST_NO_DYLINK_VARIANT, noDylinkVariant,
      withoutCustomSection(read(`${noDylinkVariant}.grouped`), 'dylink.0'));
    // Bytes that already declare grouped memory, under a library's name.
    fs.writeFile(GUEST_PRE_GROUPED, read(`${library}.grouped`), 0o755);
    image = fs.saveImage();
  } finally { fs.reset(); }
}, 600_000);
afterAll(() => { if (build) rmSync(build, { recursive: true, force: true }); });

/** The fixture's line for a grouped dlopen the loader refused: the
 * boundary first, then the host's reason, then the library. */
const refusal = (path: string, reason = ''): string => `${reason}: ${path}\n`;
const BOUNDARY = 'no-variant grouped dlopen needs a translated variant (wasm32-kandelo-shared-memory --side-module) at memory-group/';

/** One group of 1 GiB for the program each grouped case starts. */
const GROUP = memoryGroupOfPages(16384);

async function run(backend: 'ordinary' | 'memory-group', second = GUEST_NO_VARIANT, ...rest: string[]) {
  let stdout = '', stderr = '';
  const host = new NodeComputer({
    maxProgramMemoryBytes: 1024 * 1024 * 1024,
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
  }, {
    memoryGroups: TEST_MEMORY_GROUPS,
  });
  try {
    await host.start({
      from: await image,
      kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
    });
    const { exit } = await internals(host).spawn(GUEST_MAIN, ['grouped-side-module', GUEST_LIB, second, ...rest],
      backend === 'memory-group' ? { memoryGroup: GROUP } : {});
    const status = await exit;
    return { status, stdout, stderr };
  } finally {
    await host.destroy();
  }
}

describe.skipIf(kernelPath === null)('grouped side modules', () => {
  it('grouped_dlopen_loads_any_translated_side_module', async () => {
    const ordinary = await run('ordinary');
    const grouped = await run('memory-group');
    const detail = JSON.stringify({ ordinary, grouped }, null, 1);
    expect(ordinary.status, detail).toBe(0);
    expect(grouped.status, detail).toBe(0);
    const lines = (text: string) => text.split('\n')
      .filter(line => line && !line.startsWith('no-variant '));
    expect(lines(grouped.stdout), detail).toEqual(lines(ordinary.stdout));
    // The runs differ in backend, as the refusal and the group show.
    expect(ordinary.stdout).toContain('no-variant loaded\n');
    expect(grouped.stdout).toContain(BOUNDARY);
    expect(grouped.stdout).toContain(refusal(GUEST_NO_VARIANT, 'none installed'));
    // The grouped transcript matches the ordinary one above; the
    // thread-local lines are checked in their own case below.
    expect(lines(ordinary.stdout).filter(line => !line.startsWith('tls'))).toEqual([
      'vtable circle=12/circle square=9/square',
      'rtti side-circle=1 main-square=0',
      'rtti main-box-as-rect=16/box main-circle-as-rect=0 typeid-box=1',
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
  // whichever module defines it (slice 7 round 4). Each thread that did not
  // load the module gets its own block, initialized from the module's image
  // (`threadLocalStorage: "fresh"` in host/src/program/dylink.ts): threads started
  // before and after the main thread's dlopen. A thread's exit and dlclose
  // unmap the blocks, and a fork from a thread keeps that thread's values
  // and block. A module a pthread loads, with the main thread's block for
  // it, is pthread_dlopen_serves_every_thread below.
  it('side_module_thread_local_is_per_thread', async () => {
    for (const backend of ['ordinary', 'memory-group'] as const) {
      const result = await run(backend);
      const detail = `${backend}: ${JSON.stringify(result)}`;
      expect(result.status, detail).toBe(0);
      expect(result.stdout, detail).toContain('tls main=11 t0=7->100 t1=7->200\n');
      expect(result.stdout, detail).toContain('tls-exit leaked=0\n');
      // The child exits 0 only if it read the forking thread's 500, a dlsym
      // of a thread-local symbol named the forking thread's object, and its
      // dlclose unmapped that block (round 5, C4).
      expect(result.stdout, detail).toContain('tls-fork child=500 dlsym=1 dlclose=0 mapped=1->0\n');
      expect(result.stdout, detail).toContain('tls-fork status=0 main=11\n');
      expect(result.stdout, detail).toContain('tls-late main=21 t=7->300 dlsym=1\n');
      expect(result.stdout, detail).toContain('tls-dlclose own=1 dlclose=0 mapped=1->0\n');
      // The cost of a thread's own block: one 64 KiB mapping (a Wasm page)
      // per thread per TLS-bearing module (review M4).
      expect(result.stdout, detail).toContain('tls-block bytes=65536\n');
    }
  }, 300_000);

  // POSIX: dlsym of a thread-local object names the calling thread's
  // instance. Lost in the develop merge (round 6), when dlsym moved into
  // the guest; restored in round 7 by the loader's TLS_BASE request.
  it('dlsym_of_a_thread_local_symbol_names_the_calling_threads_object', async () => {
    for (const backend of ['ordinary', 'memory-group'] as const) {
      const result = await run(backend);
      const detail = `${backend}: ${JSON.stringify(result)}`;
      expect(result.stdout, detail).toContain('tls-dlsym main=1 thread=1\n');
      // A thread started before the dlopen, whose first use of the module
      // is the dlsym (review 9h M9).
      expect(result.stdout, detail).toMatch(/^tls-late .* dlsym=1$/m);
      expect(result.stdout, detail).toContain('tls-fork status=0 main=11\n');
      expect(result.stdout, detail).toContain('tls-fork child=500 dlsym=1 dlclose=0 mapped=1->0\n');
    }
  }, 300_000);

  // Found in slice 7 round 4 (C2): in a grouped process, a child forked
  // from a pthread printed nothing. The fork itself failed: the kernel
  // gives that child the thread's channel, whose control page held no
  // dynamic-loader archive, so the child's replay found no loaded module
  // ("module activation 1 has no declaration"), and the fixture read the
  // failed fork's status as 0. The child now adopts the parent's archive.
  it('grouped_fork_child_of_a_pthread_keeps_its_stdout', async () => {
    const grouped = await run('memory-group');
    expect(grouped.stdout, JSON.stringify(grouped)).toContain('tls-fork status=0 main=11\n');
    expect(grouped.stdout, JSON.stringify(grouped)).toContain('tls-fork child=500 dlsym=1 dlclose=0 mapped=1->0\n');
  }, 300_000);

  // A module a pthread loads serves every thread: the loader calls it,
  // exits, and the main thread and a later pthread call it with their own
  // thread-local blocks; then the main thread closes it (slice 7 C1).
  it('pthread_dlopen_serves_every_thread', async () => {
    for (const backend of ['ordinary', 'memory-group'] as const) {
      const result = await run(backend, GUEST_NO_VARIANT, 'thread-load');
      const detail = `${backend}: ${JSON.stringify(result)}`;
      expect(result.status, detail).toBe(0);
      expect(result.stdout, detail).toBe([
        'thread-load loader count=1 tls=7->41 callback=11',
        'thread-load main count=2 tls=7 callback=13 circle=12/circle',
        'thread-load second tls=7->42 count=3 main=43',
        'thread-load dlclose 0',
        'grouped-side-module PASS',
        '',
      ].join('\n'));
    }
  }, 300_000);

  it('grouped_dlopen_without_variant_keeps_no_group_pages', async () => {
    // The program pauses at each marker; the test reads the group's
    // accounting there, then lets it continue with one stdin byte.
    const host = new NodeComputer({
      maxProgramMemoryBytes: 1024 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); wake(); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      memoryGroups: TEST_MEMORY_GROUPS,
    });
    let stdout = '', stderr = '', wake = () => {};
    const marker = (text: string) => new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(Error(`no "${text}" in ${JSON.stringify({ stdout, stderr })}`)), 120_000);
      wake = () => { if (stdout.includes(text)) { clearTimeout(timer); resolve(); } };
      wake();
    });
    try {
      await host.start({
        from: await image,
        kernel: Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer,
      });
      const { pid, exit } = await internals(host).spawn(GUEST_MAIN,
        ['grouped-side-module', GUEST_LIB, GUEST_NO_VARIANT, 'sample', GUEST_UNSTAMPED],
        { memoryGroup: GROUP, stdin: 'open' });
      const pages: number[] = [];
      for (const text of ['sample start\n', 'sample before\n', 'sample refused refused\n', 'sample refused-again refused\n',
        'sample loaded 1\n']) {
        await marker(text);
        const [usage] = await internals(host).getMemoryGroupUsage();
        expect(usage?.backing, 'a grouped run has group backing').toBeTruthy();
        // This case compares 64 KiB page counts, the unit a loader mapping takes.
        pages.push(usage!.backing!.allocatedBytes / 65536);
        host.appendStdinData(pid, new Uint8Array([0x0a]));
      }
      expect(await exit, JSON.stringify({ stdout, stderr })).toBe(0);
      const [start, before, refused, again, loaded] = pages as [number, number, number, number, number];
      console.log('group allocated pages', JSON.stringify({ start, before, refused, again, loaded }));
      // The process's first refusal (the warm-up) keeps at most the one page
      // of the dlopen archive header its first loader operation creates.
      expect(before - start, JSON.stringify(pages)).toBeLessThanOrEqual(1);
      // A refusal keeps nothing: the first and the second leave every page
      // as it was. The control shows that loading a module is visible here.
      // The one page a first refusal used to keep (157 -> 158) is the
      // process's dlopen archive header, which the first loader operation
      // creates and every later one reuses (a new 64 KiB mapping in
      // /proc/self/maps after the first refusal, none after the second); the
      // program now refuses another library before the first sample.
      expect(refused, JSON.stringify(pages)).toBe(before);
      expect(again, JSON.stringify(pages)).toBe(refused);
      expect(loaded, JSON.stringify(pages)).toBeGreaterThan(again);
    } finally {
      await host.destroy();
    }
  }, 300_000);

  // The host's reason reaches dlerror (restored in round 7 through the
  // loader's REASON request, after the develop merge had replaced it with
  // "side module activation failed: <path>").
  it('grouped_dlopen_without_variant_names_the_boundary_first', async () => {
    const grouped = await run('memory-group');
    // The boundary leads and the library ends the line, so libc's dlerror
    // buffer loses only the tail of a long path.
    expect(grouped.stdout).toMatch(new RegExp('no-variant grouped dlopen needs a translated variant '
      + '\\(wasm32-kandelo-shared-memory --side-module\\) at memory-group/[0-9a-f]{12}…: none installed: '
      + GUEST_NO_VARIANT + '\n'));
  }, 300_000);

  it('grouped_dlopen_refuses_a_variant_naming_other_bytes', async () => {
    const ordinary = await run('ordinary', GUEST_PLANTED);
    const grouped = await run('memory-group', GUEST_PLANTED);
    expect(ordinary.stdout).toContain('no-variant loaded\n');
    expect(grouped.status).toBe(0);
    // The kernel refuses it with ENOEXEC (8), and dlerror says so.
    expect(grouped.stdout).toContain(refusal(GUEST_PLANTED, 'refused (errno 8)'));
  }, 600_000);

  // In a group, one without a digest has no variant: the translator stamps
  // its input, so the variant names other bytes.
  it.each([
    ['ordinary', GUEST_UNSTAMPED, 'the library has no digest of the program ABI it was built for'],
    ['ordinary', GUEST_OTHER_CONTRACT, 'the library was built for another version of Kandelo'],
    ['memory-group', GUEST_OTHER_CONTRACT, 'the library was built for another version of Kandelo'],
  ] as const)('refuses a library by its contract digest (%s, %s)', async (mode, library, reason) => {
    const { status, stdout } = await run(mode, library);
    expect(status).toBe(0);
    expect(stdout).toContain(`no-variant ${library}: ${reason}`);
  }, 300_000);

  it('grouped_dlopen_refuses_a_variant_behind_a_symbolic_link', async () => {
    // The final component: O_NOFOLLOW refuses it at open (ELOOP, 40).
    const file = await run('memory-group', GUEST_SYMLINKED);
    expect(file.status).toBe(0);
    expect(file.stdout).toContain(refusal(GUEST_SYMLINKED, 'unreadable (errno 40)'));
    // A directory on the way: the kernel's admission refuses it (ELOOP).
    const dir = await run('memory-group', GUEST_SYMLINKED_DIR);
    expect(dir.status).toBe(0);
    expect(dir.stdout).toContain(refusal(GUEST_SYMLINKED_DIR, 'refused (errno 40)'));
  }, 300_000);

  // Review 9b I1: program variants share the content-address root, so a
  // dlopen of a program with a grouped image (dlopen("/usr/bin/ffplay"))
  // found a valid layout and ABI and was admitted as the library's
  // variant. The kernel now requires the variant's dylink.0 section and
  // refuses it (ENOEXEC) before the loader sees it; the process goes on,
  // so the kernel answered rather than trapped.
  it('grouped_dlopen_refuses_a_programs_grouped_image', async () => {
    const grouped = await run('memory-group', GUEST_MAIN);
    expect(grouped.status).toBe(0);
    // Since the develop merge the guest-owned loader refuses it first, at
    // inspection (a program has no dylink.0), before any variant lookup.
    expect(grouped.stdout).toContain(refusal(GUEST_MAIN, 'no-variant not a shared library (no dylink.0 section)'));
    expect(grouped.stdout).toContain('grouped-side-module PASS\n');
  }, 300_000);

  // The kernel's dylink.0 requirement end to end (review 9h M8): the
  // library itself is a side module, so the guest's inspection passes and
  // the grouped load reaches variant admission, where a variant without
  // dylink.0 is refused (ENOEXEC, 8). The ordinary process never reads the
  // variant and loads the library.
  it('grouped_dlopen_refuses_a_variant_without_dylink', async () => {
    const ordinary = await run('ordinary', GUEST_NO_DYLINK_VARIANT);
    expect(ordinary.stdout, JSON.stringify(ordinary)).toContain('no-variant loaded\n');
    const grouped = await run('memory-group', GUEST_NO_DYLINK_VARIANT);
    expect(grouped.status, JSON.stringify(grouped)).toBe(0);
    expect(grouped.stdout, JSON.stringify(grouped)).toContain(refusal(GUEST_NO_DYLINK_VARIANT, 'refused (errno 8)'));
  }, 300_000);

  it('grouped_dlopen_refuses_bytes_that_are_already_translated', async () => {
    const grouped = await run('memory-group', GUEST_PRE_GROUPED);
    expect(grouped.status).toBe(0);
    expect(grouped.stdout).toContain(
      `no-variant grouped dlopen refuses a module that is already translated; dlopen the library: ${GUEST_PRE_GROUPED}\n`);
  }, 300_000);
});
