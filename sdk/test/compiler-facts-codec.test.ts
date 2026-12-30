import { execFile } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { inflateSync } from 'node:zlib';
import { expect, it } from 'vitest';

it('preserves every record when the compiler packs a large facts chunk', async () => {
  const root = mkdtempSync(join(tmpdir(), 'kandelo-packed-facts-'));
  const names = Array.from({ length: 1024 }, (_, i) => `large_facts_${i}_${'x'.repeat(320)}`);
  try {
    const source = join(root, 'large.c');
    const object = join(root, 'large.o');
    writeFileSync(source, names.map(name =>
      `void ${name}(void (*callback)(int)) { callback(3); callback(5); callback(9); }`
    ).join('\n'));
    await promisify(execFile)('wasm32-kandelo-cc', ['-O1', '-c', source, '-o', object], {
      maxBuffer: 1024 * 1024,
    });
    const sections = WebAssembly.Module.customSections(
      new WebAssembly.Module(readFileSync(object)), 'kandelo.calltypes',
    );
    expect(sections).toHaveLength(1);
    const frame = Buffer.from(sections[0]!);
    expect(frame.subarray(0, 8)).toEqual(Buffer.from('KCTZ\0\0\0\x01', 'binary'));
    const rawSize = Number(frame.readBigUInt64LE(8));
    const packedSize = Number(frame.readBigUInt64LE(16));
    expect(rawSize).toBeGreaterThanOrEqual(1024 * 1024);
    expect(frame.byteLength).toBe(24 + packedSize);
    expect(packedSize).toBeLessThan(rawSize);
    const text = inflateSync(frame.subarray(24), { maxOutputLength: rawSize });
    expect(text.byteLength).toBe(rawSize);
    const records = text.toString('utf8');
    expect(records).toMatch(/^#kandelo-calltypes\t5\nM\t/);
    const definitions = records.split('\n').filter(line => line.startsWith('F\t'));
    expect(definitions).toHaveLength(names.length);
    for (const name of names) expect(definitions.some(line => line.startsWith(`F\t${name}\t`))).toBe(true);
    // The three calls of each function don't repeat its name.
    const calls = records.split('\n').filter(line => /^[CSY]\t/.test(line));
    expect(calls).toHaveLength(names.length * 3 * 2);
    for (const line of calls) expect(line.split('\t')[1]).toBe('');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 120_000);

it('remaps lambda locations in IR record fields across build directories', async () => {
  const root = mkdtempSync(join(tmpdir(), 'kandelo-record-facts-'));
  const sourceText = [
    'template <typename Callable> struct Holder { struct Entry { void (*address)(); }; };',
    'template <typename Callable> __attribute__((noinline))',
    'void call(typename Holder<Callable>::Entry *entry) { entry->address(); }',
    'void record(void *entry) {',
    '  auto lambda = [] {};',
    '  call<decltype(lambda)>(static_cast<Holder<decltype(lambda)>::Entry *>(entry));',
    '}',
  ].join('\n');
  try {
    const objects = [];
    for (const name of ['checkout (one)', 'checkout-two']) {
      const directory = join(root, name);
      mkdirSync(directory);
      const source = join(directory, 'record.cc');
      const object = join(directory, 'record.o');
      writeFileSync(source, sourceText);
      await promisify(execFile)('wasm32-kandelo-c++', [
        '-O1', '-c', '-ffile-prefix-map=' + directory + '=/kandelo/record-facts',
        source, '-o', object,
      ]);
      objects.push(readFileSync(object));
    }
    expect(objects[0]).toEqual(objects[1]);
    const sections = WebAssembly.Module.customSections(
      new WebAssembly.Module(objects[0]!), 'kandelo.calltypes',
    );
    expect(sections).toHaveLength(1);
    const records = Buffer.from(sections[0]!).toString('utf8');
    expect(records).toContain('field\tstruct.Holder<(lambda at /kandelo/record-facts/record.cc:5:17)>::Entry:0');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 120_000);
