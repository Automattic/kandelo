// Reads a Wasm module's function-import result types, so a host can build
// placeholder imports that return a value of the right JavaScript type
// (BigInt for i64). The JS API exposes no import signatures.

export interface ImportSignature {
  module: string;
  name: string;
  kind: "function" | "memory" | "global" | "table" | "tag";
  /** First result's value type byte (0x7f i32, 0x7e i64), or 0 for none. */
  result: number;
}

function leb(buf: Uint8Array, pos: number): [number, number] {
  let result = 0;
  let shift = 0;
  let byte: number;
  do {
    byte = buf[pos++]!;
    result += (byte & 0x7f) * 2 ** shift;
    shift += 7;
  } while (byte & 0x80);
  return [result, pos];
}

function skipLimits(buf: Uint8Array, pos: number): number {
  const flags = buf[pos++]!;
  [, pos] = leb(buf, pos);
  if (flags & 1) [, pos] = leb(buf, pos);
  return pos;
}

export function readImportSignatures(bytes: ArrayBuffer | Uint8Array): ImportSignature[] {
  const buf = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  const typeResults: number[] = [];
  const imports: ImportSignature[] = [];
  const decoder = new TextDecoder();
  let pos = 8;
  while (pos < buf.length) {
    const id = buf[pos++]!;
    let size: number;
    [size, pos] = leb(buf, pos);
    const end = pos + size;
    if (id === 1) {
      let count: number;
      [count, pos] = leb(buf, pos);
      for (let i = 0; i < count; i++) {
        if (buf[pos++] !== 0x60) throw new Error("unsupported type form in kernel module");
        let params: number;
        [params, pos] = leb(buf, pos);
        pos += params;
        let results: number;
        [results, pos] = leb(buf, pos);
        typeResults.push(results > 0 ? buf[pos]! : 0);
        pos += results;
      }
    } else if (id === 2) {
      let count: number;
      [count, pos] = leb(buf, pos);
      for (let i = 0; i < count; i++) {
        let length: number;
        [length, pos] = leb(buf, pos);
        const module = decoder.decode(buf.subarray(pos, pos + length));
        pos += length;
        [length, pos] = leb(buf, pos);
        const name = decoder.decode(buf.subarray(pos, pos + length));
        pos += length;
        const kind = buf[pos++]!;
        if (kind === 0) {
          let type: number;
          [type, pos] = leb(buf, pos);
          imports.push({ module, name, kind: "function", result: typeResults[type] ?? 0 });
        } else if (kind === 1) {
          pos++;
          pos = skipLimits(buf, pos);
          imports.push({ module, name, kind: "table", result: 0 });
        } else if (kind === 2) {
          pos = skipLimits(buf, pos);
          imports.push({ module, name, kind: "memory", result: 0 });
        } else if (kind === 3) {
          pos += 2;
          imports.push({ module, name, kind: "global", result: 0 });
        } else if (kind === 4) {
          pos++;
          [, pos] = leb(buf, pos);
          imports.push({ module, name, kind: "tag", result: 0 });
        } else {
          throw new Error(`unknown import kind ${kind}`);
        }
      }
      return imports;
    }
    pos = end;
  }
  return imports;
}
