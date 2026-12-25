import { execFileSync, spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

// How a program ends up linked against each library: the library's default,
// overridden for all libraries or for one. WHY TypeScript: it drives the SDK's
// commands as a package build does, beside the SDK's other integration tests.

const bin = resolve(import.meta.dirname, '../bin');
let dir: string;
const cc = (args: string[]) =>
  spawnSync(join(bin, 'wasm32posix-cc'), ['-O2', ...args], { cwd: dir, encoding: 'utf-8' });
const must = (args: string[]) => {
  const { status, stderr } = cc(args);
  expect(status, stderr).toBe(0);
};
/** The names of the shared libraries a program was linked against. */
const linked = (args: string[]): string[] => {
  must(['main.c', ...args, '-o', 'main.wasm']);
  const module = new WebAssembly.Module(readFileSync(join(dir, 'main.wasm')));
  const [names] = WebAssembly.Module.customSections(module, 'kandelo.dynlink');
  return names ? Buffer.from(names).toString().split('\0').filter(Boolean) : [];
};

beforeAll(() => {
  dir = mkdtempSync(join(tmpdir(), 'kandelo-shared-libraries-'));
  const library = (name: string, ...options: string[]) => {
    writeFileSync(join(dir, `${name}.c`), `int ${name}(void) { return 1; }\n`);
    must(['-c', `${name}.c`, '-o', `${name}.o`]);
    execFileSync(join(bin, 'wasm32posix-ar'), ['rcs', `lib${name}.a`, `${name}.o`], { cwd: dir });
    must(['-shared', '-fPIC', ...options, `${name}.c`, `-Wl,-soname,lib${name}.so.1`, '-o', `lib${name}.so`]);
  };
  library('big', '-fkandelo-shared-libraries', '-fkandelo-link-default=shared');
  copyFileSync(join(dir, 'libbig.so'), join(dir, 'libbig.so.1.0'));
  library('small', '-fkandelo-shared-libraries');
  // Built as on other systems, with no option of Kandelo's.
  library('plain');
  writeFileSync(join(dir, 'main.c'), `
    int big(void), small(void), plain(void);
    int main(void) { return big() + small() + plain() - 3; }
  `);
}, 120_000);
afterAll(() => rmSync(dir, { recursive: true, force: true }));

describe('linking against shared libraries', () => {
  const all = ['-L.', '-lbig', '-lsmall', '-lplain'];
  it.each([
    ['follows each library\'s default', all, ['libbig.so.1']],
    ['links all of them shared', ['-fkandelo-link=shared', ...all], ['libbig.so.1', 'libsmall.so.1', 'libplain.so.1']],
    ['links all of them static', ['-fkandelo-link=static', ...all], []],
    ['links all of them static with -static', ['-static', ...all], []],
    ['chooses for one library', ['-fkandelo-link=big:static,small:shared', ...all], ['libsmall.so.1']],
    ['prefers the choice for one library', ['-fkandelo-link=small:shared,static', ...all], ['libsmall.so.1']],
    ['follows -Bstatic and -Bdynamic by position',
      ['-L.', '-Wl,-Bstatic', '-lbig', '-Wl,-Bdynamic', '-lsmall', '-lplain'], ['libsmall.so.1', 'libplain.so.1']],
    // CMake and Meson pass the path of the file they found.
    ['applies to libraries named by path', ['./libbig.so', './libsmall.so', './libplain.a'], ['libbig.so.1']],
    ['overrides a library named by the path of its versioned file',
      ['-fkandelo-link=static', './libbig.so.1.0', './libsmall.a', './libplain.a'], []],
    ['overrides libraries named by path',
      ['-fkandelo-link=static', './libbig.so', './libsmall.so', './libplain.a'], []],
  ])('%s', (_name, args, names) => {
    expect(linked(args)).toEqual(names);
  }, 60_000);

  it('links a program against a library built with plain -shared', () => {
    expect(linked(['-fkandelo-link=plain:shared', ...all])).toEqual(['libbig.so.1', 'libplain.so.1']);
    // It keeps its Wasm exports, which older programs' loaders look for.
    const plain = new WebAssembly.Module(readFileSync(join(dir, 'libplain.so')));
    expect(WebAssembly.Module.exports(plain).map(({ name }) => name)).toContain('plain');
  }, 60_000);

  it('says when a library has no static form', () => {
    rmSync(join(dir, 'libsmall.a'));
    expect(linked(all)).toEqual(['libbig.so.1', 'libsmall.so.1']);
    const { status, stderr } = cc(['main.c', '-fkandelo-link=static', ...all, '-o', 'main.wasm']);
    expect(status).not.toBe(0);
    expect(stderr).toContain('libsmall is to be linked statically');
  }, 60_000);
});
