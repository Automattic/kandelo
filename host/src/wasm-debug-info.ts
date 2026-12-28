/** Worker-local diagnostic metadata; filenames never authorize file access. */
import { sha256 } from "@noble/hashes/sha2.js";
import { decodeProgramText, type ProgramBytes } from "./program-bytes";
import { readWasmImportDescriptors } from "./constants";

const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const encoder = new TextEncoder();
const METADATA_BYTES = 64 * 1024 * 1024;
const ROWS = 1_000_000;
const FILES = 4096;
const PATH_BYTES = 16 * 1024;
const BASE64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/** Comma-separated scope items, each a sequence of base64 VLQs. */
function* items(text: string): Generator<{ unsigned(): number; signed(): number; done(): boolean }> {
  for (const item of text.split(",")) {
    if (!item.length) continue;
    let position = 0;
    const unsigned = () => {
      let value = 0;
      for (let shift = 0; ; shift += 5) {
        require(position < item.length && shift <= 50, "truncated or overflowing scope value");
        const digit = BASE64.indexOf(item[position++]);
        require(digit >= 0, "invalid scope base64");
        value += (digit & 31) * 2 ** shift;
        require(Number.isSafeInteger(value), "scope value exceeds exact range");
        if (digit < 32) return value;
      }
    };
    const signed = () => { const value = unsigned(); return Math.floor(value / 2) * (value % 2 ? -1 : 1); };
    yield { unsigned, signed, done: () => position >= item.length };
  }
}
function require(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(`Wasm debug information: ${message}`);
}

class Reader {
  constructor(readonly bytes: Uint8Array, public position = 0, readonly end = bytes.length) {}
  byte(): number {
    require(this.position < this.end, "truncated metadata");
    return this.bytes[this.position++];
  }
  u32(): number {
    let value = 0;
    for (let shift = 0; shift <= 28; shift += 7) {
      const byte = this.byte();
      require(shift < 28 || byte < 16, "invalid u32 LEB");
      value += (byte & 127) * 2 ** shift;
      if (byte < 128) return value;
    }
    throw new Error("Wasm debug information: invalid u32 LEB");
  }
  text(maximum: number): string {
    const length = this.u32();
    require(length <= maximum && length <= this.end - this.position, "string exceeds budget or section");
    const text = decodeProgramText(decoder, this.bytes.subarray(this.position, this.position + length));
    this.position += length;
    return text;
  }
}

export interface SourceLocation { readonly file: string; readonly line: number; readonly column: number }
/** One logical frame: an inlined function, or the engine frame's own. */
export interface SourceFrame { readonly name?: string; readonly location: SourceLocation; readonly inlined: boolean }
interface InlineCaller { readonly name?: number; readonly file: number; readonly line: number; readonly column: number }
export interface SourceBreakpoint extends SourceLocation { readonly pc: number }
interface Section { id: number; start: number; end: number; name?: string; data?: number }
function sections(bytes: Uint8Array): Section[] {
  require(bytes.length >= 8 && bytes[0] === 0 && bytes[1] === 97 && bytes[2] === 115 && bytes[3] === 109 && bytes[4] === 1 && bytes[5] === 0 && bytes[6] === 0 && bytes[7] === 0, "expected a core module");
  const reader = new Reader(bytes, 8);
  const result: Section[] = [];
  while (reader.position < reader.end) {
    require(result.length < 4096, "too many sections");
    const id = reader.byte();
    const length = reader.u32();
    const start = reader.position;
    require(length <= reader.end - start, "section exceeds module");
    const end = start + length;
    const custom = new Reader(bytes, start, end);
    const name = id === 0 ? custom.text(PATH_BYTES) : undefined;
    result.push({ id, start, end, name, data: id === 0 ? custom.position : undefined });
    reader.position = end;
  }
  return result;
}

class SourceMap {
  private readonly offsets: Float64Array;
  private readonly locations: Uint32Array;
  private readonly files: string[];
  private readonly names: string[] = [];
  /** Per row: index into `stacks`, 0 when the code was not inlined. */
  private readonly rowStacks: Uint32Array;
  /** Callers (outermost first) and the innermost function name. */
  private readonly stacks: { callers: InlineCaller[]; name?: number }[] = [{ callers: [] }];
  constructor(input: Uint8Array, private readonly code: Section, module: Uint8Array) {
    require(input.length >= 48 && input.length - 48 <= METADATA_BYTES, "invalid map size");
    // Version 1 is a flat map; version 2 adds inlined call stacks (the
    // scopes proposal's `scopes` and `ranges`, 2026-11-10 shape).
    require(input.subarray(0, 8).every((byte, index) => byte === [75, 68, 66, 71, input[4], 0, 0, 0][index]) && (input[4] === 1 || input[4] === 2), "unsupported map format");
    const view = new DataView(input.buffer, input.byteOffset, input.byteLength);
    require(view.getBigUint64(8, true) === BigInt(code.start), "stale map: Code section moved");
    const digest = sha256(module.subarray(code.start, code.end));
    require(digest.every((byte, index) => byte === input[16 + index]), "stale map: code changed");
    const json = JSON.parse(decodeProgramText(decoder, input.subarray(48)));
    require(json && json.version === 3 && json.sections === undefined && (json.sourceRoot === undefined || json.sourceRoot === ""), "expected flat source-map v3");
    require(Array.isArray(json.sources) && json.sources.length <= FILES, "source file budget exceeded");
    let pathBytes = 0;
    this.files = json.sources.map((file: unknown) => {
      require(typeof file === "string" && file.length <= PATH_BYTES, "invalid source filename");
      const length = encoder.encode(file).length;
      pathBytes += length;
      require(length <= PATH_BYTES && pathBytes <= 4 * 1024 * 1024, "source path budget exceeded");
      return file;
    });
    if (json.names !== undefined) {
      require(Array.isArray(json.names) && json.names.length <= ROWS, "source-map name budget exceeded");
      for (const name of json.names) {
        require(typeof name === "string" && encoder.encode(name).length <= PATH_BYTES, "invalid source-map name");
        this.names.push(name);
      }
    }
    require(typeof json.mappings === "string" && !json.mappings.includes(";"), "expected one generated Wasm line");
    const mappings: string = json.mappings;
    let count = mappings.length ? 1 : 0;
    for (let index = 0; index < mappings.length; index++) if (mappings[index] === ",") count++;
    require(count <= ROWS, "source row budget exceeded");
    this.offsets = new Float64Array(count);
    this.locations = new Uint32Array(count * 3).fill(0xffffffff);
    this.rowStacks = new Uint32Array(count);
    const rowNames = new Int32Array(count).fill(-1);
    let position = 0;
    const values = [0, 0, 0, 0, 0];
    for (let row = 0; row < count; row++) {
      let fields = 0;
      while (position < mappings.length && mappings[position] !== ",") {
        require(fields < 5, "too many mapping fields");
        let value = 0;
        let shift = 0;
        for (;;) {
          require(position < mappings.length && shift <= 50, "truncated or overflowing mapping");
          const digit = BASE64.indexOf(mappings[position++]);
          require(digit >= 0, "invalid mapping base64");
          value += (digit & 31) * 2 ** shift;
          require(Number.isSafeInteger(value), "mapping delta exceeds exact range");
          if (digit < 32) break;
          shift += 5;
        }
        const delta = Math.floor(value / 2) * (value % 2 ? -1 : 1);
        require(fields !== 0 || delta >= 0, "unordered mapping");
        values[fields] += delta;
        require(Number.isSafeInteger(values[fields]), "mapping value exceeds exact range");
        fields++;
      }
      require(fields === 1 || fields === 4 || fields === 5, "invalid mapping fields");
      require(values[0] >= code.start && values[0] <= code.end, "mapping outside Code");
      this.offsets[row] = values[0];
      if (fields > 1) {
        require(values[0] < code.end && values[1] >= 0 && values[1] < this.files.length && values[2] >= 0 && values[2] <= 0xfffffffe && values[3] >= 0 && values[3] <= 0xfffffffe, "invalid mapping location");
        this.locations.set(values.slice(1, 4), row * 3);
      }
      if (fields === 5) {
        require(values[4] >= 0 && values[4] < this.names.length, "source-map name out of bounds");
        rowNames[row] = values[4];
      }
      if (position < mappings.length) position++;
    }
    if (json.ranges !== undefined) this.readStacks(json, rowNames);
  }
  /** Decode `scopes` and `ranges` into a call stack per mapped row. */
  private readStacks(json: { scopes?: unknown; ranges?: unknown }, rowNames: Int32Array): void {
    const scopeNames: (number | undefined)[][] = this.files.map(() => []);
    if (json.scopes !== undefined) {
      require(Array.isArray(json.scopes) && json.scopes.length <= this.files.length, "invalid source-map scopes");
      json.scopes.forEach((text: unknown, source: number) => {
        if (text === null) return;
        require(typeof text === "string", "invalid source-map scope");
        let name = 0;
        for (const item of items(text)) {
          if (item.unsigned() !== 1) continue;
          const flags = item.unsigned();
          item.unsigned(); item.unsigned();
          let scopeName: number | undefined;
          if (flags & 1) {
            name += item.signed();
            require(name >= 0 && name < this.names.length, "source-map scope name out of bounds");
            scopeName = name;
          }
          require(scopeNames[source].length < ROWS, "source-map scope budget exceeded");
          scopeNames[source].push(scopeName);
        }
      });
    }
    const segments = typeof json.ranges === "string" ? [json.ranges] : json.ranges;
    require(Array.isArray(segments) && segments.every(segment => typeof segment === "string"), "invalid source-map ranges");
    interface Range { start: number; end: number; depth: number; name?: number; site?: InlineCaller }
    const ranges: Range[] = [];
    for (const segment of segments as string[]) {
      let column = 0, source = 0, scope = 0;
      const open: Range[] = [];
      for (const item of items(segment)) {
        const tag = item.unsigned();
        if (tag === 4) {
          const flags = item.unsigned();
          if (flags & 1) require(item.unsigned() === 0, "Wasm generated ranges must stay on line 0");
          column += item.unsigned();
          let name: number | undefined;
          if (flags & 2) {
            const delta = item.signed();
            source += delta;
            scope = delta === 0 ? scope + item.signed() : item.unsigned();
            const names = scopeNames[source];
            require(names !== undefined && scope >= 0 && scope < names.length, "generated range names an unknown scope");
            name = names[scope];
          }
          require(ranges.length + open.length < ROWS, "source-map range budget exceeded");
          open.push({ start: column, end: column, depth: open.length, name });
        } else if (tag === 5) {
          const first = item.unsigned();
          if (item.done()) column += first;
          else { require(first === 0, "Wasm generated ranges must stay on line 0"); column += item.unsigned(); }
          const range = open.pop();
          require(range !== undefined, "unbalanced generated range end");
          range.end = column;
          ranges.push(range);
        } else if (tag === 8) {
          const file = item.unsigned(), line = item.unsigned(), at = item.unsigned();
          require(file < this.files.length && line <= 0xfffffffe && at <= 0xfffffffe, "invalid call site");
          const range = open.at(-1);
          require(range !== undefined, "call site outside a generated range");
          range.site = { file, line, column: at };
        } else {
          // Relative call sites need scope extents that no supported writer emits.
          require(tag !== 9, "relative generated call sites are unsupported");
        }
      }
      require(open.length === 0, "unterminated generated range");
    }
    ranges.sort((a, b) => a.start - b.start || a.depth - b.depth);
    const keys = new Map<string, number>([["", 0]]);
    let next = 0;
    let active: Range[] = [];
    for (let row = 0; row < this.offsets.length; row++) {
      const pc = this.offsets[row];
      while (next < ranges.length && ranges[next].start <= pc) active.push(ranges[next++]);
      active = active.filter(range => range.start <= pc && pc < range.end).sort((a, b) => a.depth - b.depth);
      if (this.locations[row * 3] === 0xffffffff) continue;
      // The caller of each inlined range is the enclosing frame's function.
      const callers: InlineCaller[] = [];
      let frameName = active[0]?.name;
      active.forEach((range, index) => {
        if (!range.site) return;
        callers.push({ ...range.site, name: index === 0 ? undefined : frameName });
        frameName = range.name;
      });
      if (!callers.length) continue;
      const name = rowNames[row] >= 0 ? rowNames[row] : frameName;
      const key = JSON.stringify([callers, name]);
      let id = keys.get(key);
      if (id === undefined) {
        require(this.stacks.length < ROWS, "inlined call stack budget exceeded");
        id = this.stacks.length;
        keys.set(key, id);
        this.stacks.push({ callers, name });
      }
      this.rowStacks[row] = id;
    }
  }
  /** The logical frames at `pc`, innermost first; the last is the engine
   * frame's own function, which the caller names. */
  frames(pc: number): SourceFrame[] | undefined {
    const row = this.row(pc);
    const location = this.lookup(pc);
    if (row === undefined || location === undefined) return;
    const stack = this.stacks[this.rowStacks[row]];
    const at = (caller: InlineCaller): SourceLocation => ({ file: this.files[caller.file], line: caller.line + 1, column: caller.column + 1 });
    const name = (index?: number) => index === undefined ? undefined : this.names[index];
    if (!stack.callers.length) return [{ location, inlined: false }];
    const frames: SourceFrame[] = [{ name: name(stack.name), location, inlined: true }];
    for (let index = stack.callers.length - 1; index >= 1; index--) {
      frames.push({ name: name(stack.callers[index].name), location: at(stack.callers[index]), inlined: true });
    }
    frames.push({ location: at(stack.callers[0]), inlined: false });
    return frames;
  }
  private row(pc: number): number | undefined {
    if (pc < this.code.start || pc >= this.code.end) return;
    let low = 0, high = this.offsets.length;
    while (low < high) {
      const middle = Math.floor((low + high) / 2);
      if (this.offsets[middle] <= pc) low = middle + 1; else high = middle;
    }
    return low === 0 ? undefined : low - 1;
  }
  lookup(pc: number): SourceLocation | undefined {
    if (pc < this.code.start || pc >= this.code.end) return;
    let low = 0, high = this.offsets.length;
    while (low < high) {
      const middle = Math.floor((low + high) / 2);
      if (this.offsets[middle] <= pc) low = middle + 1; else high = middle;
    }
    if (low === 0) return;
    const index = (low - 1) * 3;
    if (this.locations[index] === 0xffffffff) return;
    return { file: this.files[this.locations[index]], line: this.locations[index + 1] + 1, column: this.locations[index + 2] + 1 };
  }
  breakpoints(file: string, line: number, column?: number): SourceBreakpoint[] {
    // A basename can name several source files. Refuse ambiguity rather than
    // silently setting a breakpoint in a different crate's main.rs.
    const matches = this.files.includes(file) ? [file] : [...new Set(this.files.filter(name =>
      !file.startsWith("/") && name.endsWith(`/${file}`)))];
    require(matches.length <= 1, `ambiguous breakpoint filename ${JSON.stringify(file)}`);
    if (!matches.length) return [];
    const result: SourceBreakpoint[] = [];
    for (let row = 0; row < this.offsets.length; row++) {
      const index = row * 3;
      // Equal-offset records obey the same last-record rule as lookup().
      if (this.offsets[row] === this.offsets[row + 1]) continue;
      if (this.files[this.locations[index]] !== matches[0] || this.locations[index + 1] + 1 !== line
        || (column !== undefined && this.locations[index + 2] + 1 !== column)) continue;
      require(result.length < 4096, "breakpoint location budget exceeded");
      result.push({ file: matches[0], line, column: this.locations[index + 2] + 1, pc: this.offsets[row] });
    }
    return result;
  }
}

export class WasmDebugInfo {
  readonly sha256: Uint8Array;
  private readonly names = new Map<number, string>();
  private readonly bodies: Float64Array;
  private readonly imported: number;
  private readonly map?: SourceMap;
  constructor(bytes: ProgramBytes) {
    const input = new Uint8Array(bytes);
    const all = sections(input);
    const code = all.filter(section => section.id === 10);
    require(code.length === 1, "expected one Code section");
    this.imported = readWasmImportDescriptors(bytes).filter(({ kind }) => kind === "function").length;
    const bodies = new Reader(input, code[0].start, code[0].end);
    const count = bodies.u32();
    require(count <= ROWS, "function budget exceeded");
    this.bodies = new Float64Array(count * 2);
    for (let index = 0; index < count; index++) {
      const length = bodies.u32();
      require(length <= bodies.end - bodies.position, "function exceeds Code section");
      this.bodies[index * 2] = bodies.position;
      bodies.position += length;
      this.bodies[index * 2 + 1] = bodies.position;
    }
    require(bodies.position === bodies.end, "unexpected trailing code");
    const nameSections = all.filter(section => section.name === "name");
    require(nameSections.length <= 1, "duplicate name section");
    for (const section of nameSections) {
      require(section.end - section.data! <= METADATA_BYTES, "name section exceeds budget");
      const reader = new Reader(input, section.data, section.end);
      while (reader.position < reader.end) {
        const tag = reader.byte(), length = reader.u32();
        require(length <= reader.end - reader.position, "invalid name subsection");
        const end = reader.position + length;
        if (tag === 1) {
          const functions = new Reader(input, reader.position, end);
          const count = functions.u32();
          require(count <= ROWS, "function name budget exceeded");
          for (let index = 0; index < count; index++) {
            const key = functions.u32();
            require(!this.names.has(key) && key < this.imported + this.bodies.length / 2, "invalid function name index");
            this.names.set(key, functions.text(4096));
          }
          require(functions.position === end, "trailing function names");
        }
        reader.position = end;
      }
    }
    const maps = all.filter(section => section.name === "kandelo.debug.lines");
    require(maps.length <= 1, "duplicate source map");
    if (maps.length) this.map = new SourceMap(input.subarray(maps[0].data, maps[0].end), code[0], input);
    this.sha256 = sha256(input);
  }
  /**
   * `location` is the innermost source position at `pc`. `frames` lists the
   * logical frames there, innermost first: inlined functions, then this
   * engine frame's own function at the call into the first of them.
   */
  resolve(index: number, pc?: number): { name?: string; location?: SourceLocation; frames?: SourceFrame[] } | undefined {
    const body = index - this.imported;
    if (!Number.isInteger(body) || body < 0 || body >= this.bodies.length / 2) return;
    if (pc !== undefined && (pc < this.bodies[body * 2] || pc >= this.bodies[body * 2 + 1])) return;
    const name = this.names.get(index);
    const frames = pc === undefined ? undefined : this.map?.frames(pc)?.map(frame => frame.inlined ? frame : { ...frame, name });
    return { name, location: pc === undefined ? undefined : this.map?.lookup(pc), frames };
  }
  /** Resolve a debugger's absolute Wasm offset only within a real function. */
  resolvePc(pc: number): { index: number; name?: string; location?: SourceLocation; frames?: SourceFrame[] } | undefined {
    if (!Number.isSafeInteger(pc) || pc < 0) return;
    let low = 0, high = this.bodies.length / 2;
    while (low < high) {
      const middle = Math.floor((low + high) / 2);
      if (this.bodies[middle * 2] <= pc) low = middle + 1; else high = middle;
    }
    if (low === 0) return;
    const index = low - 1 + this.imported;
    const resolved = this.resolve(index, pc);
    return resolved && { index, ...resolved };
  }
  /** Filenames select diagnostic metadata; they never authorize file access. */
  breakpoints(file: string, line: number, column?: number): SourceBreakpoint[] {
    require(file.length > 0 && file.length <= PATH_BYTES && encoder.encode(file).length <= PATH_BYTES && !file.includes("\0"), "invalid breakpoint filename");
    require(Number.isSafeInteger(line) && line > 0 && line <= 0xffffffff, "invalid breakpoint line");
    require(column === undefined || (Number.isSafeInteger(column) && column > 0 && column <= 0xffffffff), "invalid breakpoint column");
    return (this.map?.breakpoints(file, line, column) ?? [])
      .filter(location => this.resolvePc(location.pc)?.location !== undefined);
  }
}
