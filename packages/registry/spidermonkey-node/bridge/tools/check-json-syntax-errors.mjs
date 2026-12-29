// Compares src/json-syntax-error-inl.h with the JSON.parse of the Node that
// runs this script, which should be the Node release the port tracks:
//
//   node tools/check-json-syntax-errors.mjs [count] [seed]
//
// WHY: JavaScript, because the reference is Node's own JSON.parse. Needs a
// host C++ compiler (CXX, default c++). It is a developer check for changes
// to the scanner; the guest's own test is in
// packages/registry/spidermonkey/test/spidermonkey-node-compat.test.ts.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const count = Number(process.argv[2] ?? 300_000);
let seed = Number(process.argv[3] ?? Date.now() % 2 ** 31);
console.log(`${process.version} (V8 ${process.versions.v8}), ${count} texts, seed ${seed}`);
const random = (n) => (seed = (seed * 48271) % 2147483647) % n;
const pick = (list) => list[random(list.length)];

const scalars = ['0', '1', '-0', '-12', '0.5', '1e3', '1E-2', '2.25e+7', '1234567890123', 'true', 'false', 'null',
  '""', '"a"', '"0"', '"12"', '"\\n\\u0041"', '"\\u12"', '"é"', '"\u{1F600}"', '"long text in here"'];
const pieces = [...scalars, '{', '}', '[', ']', ':', ',', '"', '\\', '-', '.', 'e', '+', '00', '01', '\\x', '\\u', '\\uD83D',
  ' ', '\t', '\n', '\r', '\r\n', '\0', '\x1f', '\x7f', '\xa0', '\u2028', 'é', 'Ā', '\\é', '\\Ā', '\ud800', 'tru', 'nul', 'fals',
  'a', "'", 'undefined', 'NaN', 'Infinity', '[object Object]', '//', '\ufeff'];
const space = () => pick(['', '', '', ' ', '\n', '\r\n', '  ']);
const valid = (depth) => {
  const kind = random(depth > 3 ? 1 : 3);
  if (kind === 0) return pick(scalars);
  const items = Array.from({ length: random(4) }, () => space() +
    (kind === 1 ? '' : pick(['"a"', '"0"', '"key"', '"\\u0031"']) + space() + ':' + space()) + valid(depth + 1) + space());
  return kind === 1 ? `[${items.join(',')}]` : `{${items.join(',')}}`;
};
const text = () => {
  if (random(4) === 0) return Array.from({ length: random(6) }, () => pick(pieces)).join('');
  let value = space() + valid(0) + space();
  for (let edits = 1 + random(2); edits > 0; edits--) {
    const at = random(value.length + 1);
    const kind = random(3);
    value = value.slice(0, at) + (kind === 0 ? '' : pick(pieces)) + (kind === 2 ? '' : value.slice(at + random(3)));
  }
  return value;
};

const texts = ['', ...pieces, ...Array.from({ length: count }, text)];
const failure = (value, reviver) => {
  try { JSON.parse(value, reviver); return ''; } catch (error) { return error.message; }
};

const directory = mkdtempSync(join(tmpdir(), 'json-syntax-errors-'));
try {
  writeFileSync(join(directory, 'main.cpp'), `
#include "json-syntax-error-inl.h"
#include <cstdint>
#include <cstdio>
static bool Read(void* out, size_t size) { return std::fread(out, 1, size, stdin) == size; }
int main() {
  for (uint32_t length; Read(&length, sizeof length);) {
    std::u16string text(length, 0), message;
    if (length && !Read(text.data(), length * 2)) return 1;
    kandelo::node::JsonSyntaxErrorScanner<char16_t>(text.data(), length).Describe(&message);
    // A text of Latin-1 characters is stored in bytes, and must read the same.
    std::vector<unsigned char> bytes;
    for (char16_t c : text) if (c <= 0xFF) bytes.push_back(static_cast<unsigned char>(c));
    if (bytes.size() == length) {
      std::u16string narrow;
      kandelo::node::JsonSyntaxErrorScanner<unsigned char>(bytes.data(), length).Describe(&narrow);
      if (narrow != message) return 2;
    }
    const uint32_t size = message.size();
    std::fwrite(&size, sizeof size, 1, stdout);
    std::fwrite(message.data(), 2, size, stdout);
  }
}
`);
  const program = join(directory, 'main');
  execFileSync(process.env.CXX ?? 'c++', ['-std=c++20', '-O1', '-fsanitize=address,undefined',
    '-I', join(import.meta.dirname, '../src'), join(directory, 'main.cpp'), '-o', program], { stdio: 'inherit' });
  const input = Buffer.concat(texts.flatMap((value) => {
    const size = Buffer.alloc(4);
    size.writeUInt32LE(value.length);
    return [size, Buffer.from(value, 'utf16le')];
  }));
  const output = execFileSync(program, { input, maxBuffer: 2 ** 30 });
  let at = 0, rejected = 0, different = 0;
  const kinds = new Map();
  for (const value of texts) {
    const size = output.readUInt32LE(at) * 2;
    const actual = output.toString('utf16le', at + 4, at + 4 + size);
    at += 4 + size;
    const expected = failure(value);
    if (expected) {
      rejected++;
      const kind = expected.replace(/^(\.*)".*/s, 'quoted').replace(/ at position.*|'.', .*/s, '');
      kinds.set(kind, (kinds.get(kind) ?? 0) + 1);
    }
    // A reviver sends V8 through its other parser.
    for (const reference of [expected, failure(value, (key, item) => item)]) {
      if (actual === reference) continue;
      if (++different <= 10) console.log({ value, actual, expected: reference });
    }
  }
  for (const [kind, seen] of [...kinds].sort((a, b) => b[1] - a[1])) console.log(String(seen).padStart(8), kind);
  console.log(`${rejected} rejected, ${different} differences`);
  process.exitCode = different ? 1 : 0;
} finally {
  rmSync(directory, { recursive: true });
}
