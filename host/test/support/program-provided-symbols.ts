/**
 * The symbols a linked executable provides to side modules: its Wasm
 * exports plus the rows of its dynamic symbol index.
 *
 * The SDK links executables with
 * `--kandelo-table-bound-dynsym`, so a symbol selected only by
 * `-rdynamic`/`--export-all` is a row of the `KDS1`/`KDS2` index wasm-ld
 * writes as its own data segment, not a Wasm export. libc's loader binds
 * side-module imports from those rows (libc/glue/dynsym.c). A shared library
 * has its index in a custom section.
 *
 * WHY TypeScript: a fixture that links a test program needs this set
 * before it runs anything. The authoritative reader is xtask's
 * `side_module_imports::missing_exports`, which this mirrors for the index
 * header and row layout (docs/program-extensions.md, side module
 * mapping), using the generated layout constants; it does not validate
 * the provided-module list.
 */
import {
  LOADER_INDEX_HEADER_BYTES as INDEX_HEADER_BYTES,
  LOADER_INDEX_MAGIC_V1,
  LOADER_INDEX_MAGIC_V2,
  LOADER_INDEX_ROW_BYTES as INDEX_ROW_BYTES,
} from "../../src/generated/program-extensions";

const INDEX_MAGICS = new Set<number>([LOADER_INDEX_MAGIC_V1, LOADER_INDEX_MAGIC_V2]);

function leb(bytes: Uint8Array, at: number): [number, number] {
  let value = 0, shift = 0, offset = at;
  for (;;) {
    const byte = bytes[offset++]!;
    value += (byte & 0x7f) * 2 ** shift;
    shift += 7;
    if (!(byte & 0x80)) return [value, offset];
  }
}

function skipConstantExpression(bytes: Uint8Array, at: number): number {
  let offset = at;
  while (bytes[offset] !== 0x0b) {
    const opcode = bytes[offset++]!;
    if (opcode === 0x41 || opcode === 0x23) [, offset] = leb(bytes, offset);
    else if (opcode === 0x42) [, offset] = leb(bytes, offset);
    else throw new Error(`unexpected opcode 0x${opcode.toString(16)} in a data segment offset`);
  }
  return offset + 1;
}

function indexNames(segment: Uint8Array): string[] | undefined {
  if (segment.length < INDEX_HEADER_BYTES) return undefined;
  const view = new DataView(segment.buffer, segment.byteOffset, segment.byteLength);
  if (!INDEX_MAGICS.has(view.getUint32(0, true)) || view.getUint32(4, true) !== segment.length) return undefined;
  const count = view.getUint32(8, true);
  if (count > (segment.length - INDEX_HEADER_BYTES) / INDEX_ROW_BYTES) {
    throw new Error("malformed dynamic symbol index");
  }
  const names: string[] = [];
  for (let row = 0; row < count; row++) {
    const start = view.getUint32(INDEX_HEADER_BYTES + row * INDEX_ROW_BYTES, true);
    const end = segment.indexOf(0, start);
    if (start >= segment.length || end < 0) throw new Error("malformed dynamic symbol index");
    names.push(new TextDecoder().decode(segment.subarray(start, end)));
  }
  return names;
}

/** Every name `program` (Wasm bytes, an executable or a library) provides as an
 * export or index row. */
export function programProvidedSymbols(program: Uint8Array): Set<string> {
  const provided = new Set(
    WebAssembly.Module.exports(new WebAssembly.Module(program)).map(entry => entry.name),
  );
  let offset = 8;
  while (offset < program.length) {
    const id = program[offset++]!;
    const [size, body] = leb(program, offset);
    offset = body + size;
    if (id === 0) {
      const [length, name] = leb(program, body);
      if (new TextDecoder().decode(program.subarray(name, name + length)) === "kandelo.dynsym.v1") {
        for (const symbol of indexNames(program.subarray(name + length, offset)) ?? []) provided.add(symbol);
      }
      continue;
    }
    if (id !== 11) continue;
    let at = body;
    let segments: number;
    [segments, at] = leb(program, at);
    for (let segment = 0; segment < segments; segment++) {
      let flags: number;
      [flags, at] = leb(program, at);
      if (flags === 2) [, at] = leb(program, at);
      if (flags !== 1) at = skipConstantExpression(program, at);
      let length: number;
      [length, at] = leb(program, at);
      for (const name of indexNames(program.subarray(at, at + length)) ?? []) provided.add(name);
      at += length;
    }
  }
  return provided;
}
