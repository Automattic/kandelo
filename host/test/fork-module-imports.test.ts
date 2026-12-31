import { ForkRecordList } from "./support/fork-record-list";
import { execFileSync } from "node:child_process";
import {
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import { describe, expect, it } from "vitest";
import { ForkModuleImports, readForkImports } from "../src/program/fork-module-imports";
import { ForkModuleStateRecordKind } from "../src/program/fork-module-state";
import {
  RETIREMENT_IMPORT_CHANNEL,
  RETIREMENT_IMPORT_MODULE,
  WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE,
  WPK_FORK_IMPORTED_GLOBALS_MAGIC,
  WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_SECTION,
  WPK_FORK_IMPORTED_GLOBALS_VERSION,
  WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_MAGIC,
  WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_SECTION,
  WPK_FORK_IMPORTED_TABLES_VERSION,
  WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
} from "../src/generated/abi";

function uleb128(value: number): number[] {
  const result: number[] = [];
  do {
    let byte = value & 0x7f;
    value >>>= 7;
    if (value !== 0) byte |= 0x80;
    result.push(byte);
  } while (value !== 0);
  return result;
}

function importedGlobalsSection(
  records: ReadonlyArray<{
    module: string;
    name: string;
    reservedWord?: number;
    ownerId: number;
    typeCode: number;
    mutable?: boolean;
  }>,
): Uint8Array {
  const encoder = new TextEncoder();
  const encoded = records.map((record) => ({
    ...record,
    moduleBytes: encoder.encode(record.module),
    nameBytes: encoder.encode(record.name),
  }));
  const size = WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE
    + encoded.reduce(
      (sum, record) =>
        sum + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength + record.nameBytes.byteLength,
      0,
    );
  const bytes = new Uint8Array(size);
  const view = new DataView(bytes.buffer);
  bytes.set(WPK_FORK_IMPORTED_GLOBALS_MAGIC);
  view.setUint16(4, WPK_FORK_IMPORTED_GLOBALS_VERSION, true);
  view.setUint16(6, WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE, true);
  view.setUint32(8, encoded.length, true);
  let offset = WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE;
  for (const record of encoded) {
    const recordSize = WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
      + record.moduleBytes.byteLength + record.nameBytes.byteLength;
    view.setUint32(offset, recordSize, true);
    view.setUint32(offset + 4, record.ownerId, true);
    view.setUint8(offset + 8, record.typeCode);
    view.setUint8(
      offset + 9,
      record.mutable ? WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE : 0,
    );
    view.setUint32(offset + 12, record.moduleBytes.byteLength, true);
    view.setUint32(offset + 16, record.nameBytes.byteLength, true);
    view.setUint32(offset + 20, record.reservedWord ?? 0, true);
    bytes.set(
      record.moduleBytes,
      offset + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
    );
    bytes.set(
      record.nameBytes,
      offset + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength,
    );
    offset += recordSize;
  }
  return bytes;
}

function importedTablesSection(
  records: ReadonlyArray<{
    module: string;
    name: string;
    reservedWord?: number;
    ownerId: number;
    typeCode: number;
    table64?: boolean;
  }>,
): Uint8Array {
  const encoder = new TextEncoder();
  const encoded = records.map((record) => ({
    ...record,
    moduleBytes: encoder.encode(record.module),
    nameBytes: encoder.encode(record.name),
  }));
  const size = WPK_FORK_IMPORTED_TABLES_HEADER_SIZE
    + encoded.reduce(
      (sum, record) =>
        sum + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength + record.nameBytes.byteLength,
      0,
    );
  const bytes = new Uint8Array(size);
  const view = new DataView(bytes.buffer);
  bytes.set(WPK_FORK_IMPORTED_TABLES_MAGIC);
  view.setUint16(4, WPK_FORK_IMPORTED_TABLES_VERSION, true);
  view.setUint16(6, WPK_FORK_IMPORTED_TABLES_HEADER_SIZE, true);
  view.setUint32(8, encoded.length, true);
  let offset = WPK_FORK_IMPORTED_TABLES_HEADER_SIZE;
  for (const record of encoded) {
    const recordSize = WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
      + record.moduleBytes.byteLength + record.nameBytes.byteLength;
    view.setUint32(offset, recordSize, true);
    view.setUint32(offset + 4, record.ownerId, true);
    view.setUint8(offset + 8, record.typeCode);
    view.setUint8(offset + 9, record.table64 ? 1 : 0);
    view.setUint32(offset + 12, record.moduleBytes.byteLength, true);
    view.setUint32(offset + 16, record.nameBytes.byteLength, true);
    view.setUint32(offset + 20, record.reservedWord ?? 0, true);
    bytes.set(
      record.moduleBytes,
      offset + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
    );
    bytes.set(
      record.nameBytes,
      offset + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
        + record.moduleBytes.byteLength,
    );
    offset += recordSize;
  }
  return bytes;
}

function appendCustomSection(
  wasm: Uint8Array,
  name: string,
  data: Uint8Array,
): Uint8Array {
  const nameBytes = new TextEncoder().encode(name);
  const payload = new Uint8Array(
    uleb128(nameBytes.byteLength).length + nameBytes.byteLength + data.byteLength,
  );
  const nameLength = uleb128(nameBytes.byteLength);
  payload.set(nameLength);
  payload.set(nameBytes, nameLength.length);
  payload.set(data, nameLength.length + nameBytes.byteLength);
  const sectionSize = uleb128(payload.byteLength);
  const result = new Uint8Array(wasm.byteLength + 1 + sectionSize.length + payload.byteLength);
  result.set(wasm);
  let offset = wasm.byteLength;
  result[offset++] = 0;
  result.set(sectionSize, offset);
  offset += sectionSize.length;
  result.set(payload, offset);
  return result;
}

function compileModule(
  wat: string,
  descriptor: Uint8Array,
  tableDescriptor = importedTablesSection([]),
): WebAssembly.Module {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-imported-globals-"));
  try {
    const watPath = join(directory, "fixture.wat");
    const wasmPath = join(directory, "fixture.wasm");
    writeFileSync(watPath, wat);
    execFileSync("wat2wasm", [
      "--enable-exceptions",
      watPath,
      "-o",
      wasmPath,
    ]);
    const withGlobals = appendCustomSection(
      readFileSync(wasmPath),
      WPK_FORK_IMPORTED_GLOBALS_SECTION,
      descriptor,
    );
    const bytes = appendCustomSection(
      withGlobals,
      WPK_FORK_IMPORTED_TABLES_SECTION,
      tableDescriptor,
    );
    // Node Buffers are typed as ArrayBufferLike, while the WebAssembly
    // constructor correctly requires an owned, non-shared BufferSource.
    const owned = new Uint8Array(bytes.byteLength);
    owned.set(bytes);
    return new WebAssembly.Module(owned);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

function referenceGlobal(typeCode: number, recipeId: number): Uint8Array {
  const payload = new Uint8Array(WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE + 4);
  const view = new DataView(payload.buffer);
  view.setUint8(0, typeCode);
  view.setUint8(1, 4);
  view.setUint32(WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE, recipeId, true);
  return payload;
}

function integerGlobal(typeCode: number, value: number | bigint): Uint8Array {
  const width = typeCode === WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64 ? 8 : 4;
  const payload = new Uint8Array(WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE + width);
  const view = new DataView(payload.buffer);
  view.setUint8(0, typeCode);
  view.setUint8(1, width);
  if (width === 8) {
    view.setBigUint64(
      WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE,
      BigInt(value),
      true,
    );
  } else {
    view.setUint32(
      WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE,
      Number(value),
      true,
    );
  }
  return payload;
}

/** Instantiate a module with what `imports` gives it. */
function load(
  owner: ForkModuleImports,
  activationId: number,
  module: WebAssembly.Module,
  imports: Record<string, Record<string, unknown>> = {},
): WebAssembly.Instance {
  const prepared = owner.prepare(activationId, module, imports);
  const instance = new WebAssembly.Instance(module, prepared.imports as WebAssembly.Imports);
  prepared.complete(instance);
  return instance;
}

const NO_REFERENCES = { materialize: (): never => { throw new Error("no reference was saved"); } };

function child(records: ForkRecordList, references: { materialize(id: number, type: number): unknown } = NO_REFERENCES): ForkModuleImports {
  const owner = new ForkModuleImports("child");
  owner.openSaved(records as unknown as Parameters<ForkModuleImports["openSaved"]>[0], 0, references);
  return owner;
}

function saveGlobal(records: ForkRecordList, activationId: number, ownerId: number, payload: Uint8Array): void {
  records.appendRecord({ kind: ForkModuleStateRecordKind.MutableGlobal, activationId, ownerId, payload });
}

const I32 = WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32;
const I64 = WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64;

describe("the globals and tables that a module imports", () => {
  it("gives a child's host the value that a global had while the module's imports are read", () => {
    const module = compileModule(
      `(module
        (import "GOT.func" "callback" (global (mut i32)))
        (import "GOT.func" "callback" (global (mut i32)))
        (import "GOT.func" "wide" (global (mut i64))))`,
      importedGlobalsSection([
        { module: "GOT.func", name: "callback", ownerId: 1, typeCode: I32, mutable: true },
        { module: "GOT.func", name: "callback", ownerId: 2, typeCode: I32, mutable: true },
        { module: "GOT.func", name: "wide", ownerId: 3, typeCode: I64, mutable: true },
      ]),
    );
    for (const second of [7, 8]) {
      const records = new ForkRecordList();
      saveGlobal(records, 1, 1, integerGlobal(I32, 7));
      saveGlobal(records, 1, 2, integerGlobal(I32, second));
      saveGlobal(records, 1, 3, integerGlobal(I64, 9n));
      const owner = child(records);
      const found: Record<string, unknown> = {};
      const cell = (name: string, value: "i32" | "i64") => {
        const saved = found[name] = owner.savedValue("GOT.func", name);
        return new WebAssembly.Global({ value, mutable: true }, saved);
      };
      const start = () => load(owner, 1, module, {
        "GOT.func": {
          get callback() { return cell("callback", "i32"); },
          get wide() {
            expect(owner.savedValue("GOT.func", "missing")).toBeUndefined();
            return cell("wide", "i64");
          },
        },
      });
      if (second === 7) {
        start();
        expect(found).toEqual({ callback: 7, wide: 9n });
        // Only then, and only in a child.
        expect(owner.savedValue("GOT.func", "callback")).toBeUndefined();
      } else {
        expect(start).toThrow("imports of GOT.func.callback have conflicting saved values");
      }
    }
  });

  it("gives a child's module functions, references, exceptions and numbers before it initializes its own globals", () => {
    const provider = compileModule(
      `(module
        (func (export "callback") (result i32) i32.const 73)
        (global (export "__wpk_fork_global_1") exnref (ref.null exn)))`,
      importedGlobalsSection([]),
    );
    const consumer = compileModule(
      `(module
        (import "provider" "callback" (global $callback funcref))
        (import "provider" "token" (global $token externref))
        (import "provider" "exception" (global $exception exnref))
        (import "provider" "wide" (global $wide i64))
        (import "provider" "ratio" (global $ratio f64))
        (global (export "callback_alias") funcref (global.get $callback))
        (global (export "token_alias") externref (global.get $token))
        (global (export "exception_alias") exnref (global.get $exception))
        (global (export "wide_alias") i64 (global.get $wide))
        (global (export "ratio_alias") f64 (global.get $ratio))
        (export "__wpk_fork_global_1" (global $callback))
        (export "__wpk_fork_global_2" (global $token))
        (export "__wpk_fork_global_3" (global $exception))
        (export "__wpk_fork_global_4" (global $wide))
        (export "__wpk_fork_global_5" (global $ratio)))`,
      importedGlobalsSection([
        { module: "provider", name: "callback", ownerId: 1, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF },
        { module: "provider", name: "token", ownerId: 2, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF },
        { module: "provider", name: "exception", ownerId: 3, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF },
        { module: "provider", name: "wide", ownerId: 4, typeCode: I64 },
        { module: "provider", name: "ratio", ownerId: 5, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64 },
      ]),
    );
    const parent = new ForkModuleImports("parent");
    const parentProvider = load(parent, 1, provider);
    load(parent, 2, consumer, {
      provider: {
        callback: parentProvider.exports.callback,
        token: Object.freeze({ of: "parent" }),
        exception: parentProvider.exports.__wpk_fork_global_1,
        wide: -5n,
        ratio: 0.1,
      },
    });
    const records = new ForkRecordList();
    saveGlobal(records, 2, 1, referenceGlobal(WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF, 1));
    saveGlobal(records, 2, 2, referenceGlobal(WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF, 2));
    parent.save(records);

    const token = Object.freeze({ of: "child" });
    const instances: WebAssembly.Instance[] = [];
    const owner = child(records, {
      materialize: (id, type) => {
        expect(type).toBe(id === 1 ? WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF : WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF);
        return id === 1 ? instances[0]!.exports.callback : token;
      },
    });
    expect(() => owner.prepare(2, consumer, {})).toThrow();
    instances.push(load(owner, 1, provider));
    const made = load(owner, 2, consumer, { provider: {} }).exports as Record<string, WebAssembly.Global>;
    expect(made.callback_alias!.value).toBe(instances[0]!.exports.callback);
    expect(made.token_alias!.value).toBe(token);
    expect(made.wide_alias!.value).toBe(-5n);
    expect(made.ratio_alias!.value).toBe(0.1);
    // JavaScript cannot read an exnref, so the Global itself is passed on.
    expect(made.__wpk_fork_global_3).toBe(instances[0]!.exports.__wpk_fork_global_1);

    // The child can fork in its turn.
    owner.closeSaved();
    const again = new ForkRecordList();
    owner.save(again);
    expect(again.records().map(({ activationId, ownerId }) => [activationId, ownerId]))
      .toEqual([[2, 1], [2, 2], [2, 3], [2, 4], [2, 5]]);
  });

  it("gives a child's module the table of the module that has it, and leaves the host's own to the host", () => {
    const provider = compileModule(
      `(module
        (table (export "__wpk_fork_table_1") (export "table") 1 funcref)
        (elem (i32.const 0) $initial)
        (func $initial (result i32) i32.const 11))`,
      importedGlobalsSection([]),
    );
    const consumer = compileModule(
      `(module
        (type $f (func (result i32)))
        (import "provider" "table" (table $table 1 funcref))
        (import "env" "own" (table $own 1 funcref))
        (import "env" "own" (table $alias 1 funcref))
        (export "__wpk_fork_table_1" (table $table))
        (export "__wpk_fork_table_2" (table $own))
        (export "__wpk_fork_table_3" (table $alias))
        (func (export "call") (result i32) (call_indirect $table (type $f) (i32.const 0))))`,
      importedGlobalsSection([]),
      importedTablesSection([
        { module: "provider", name: "table", ownerId: 1, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF },
        { module: "env", name: "own", ownerId: 2, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF },
        { module: "env", name: "own", ownerId: 3, typeCode: WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF },
      ]),
    );
    let made = 0;
    const env = () => ({
      get own() { made++; return new WebAssembly.Table({ element: "anyfunc", initial: 1 }); },
    });
    const parent = new ForkModuleImports("parent");
    const { exports } = load(parent, 1, provider);
    load(parent, 2, consumer, { provider: { table: exports.table }, env: env() });
    const records = new ForkRecordList();
    parent.save(records);
    expect(records.records()).toHaveLength(1);

    made = 0;
    const owner = child(records);
    expect(() => owner.prepare(2, consumer, { env: env() }))
      .toThrow("module 2 imports provider.table from module 1, which does not have it or does not exist yet");
    const childProvider = load(owner, 1, provider);
    made = 0;
    const childConsumer = load(owner, 2, consumer, { provider: {}, env: env() });
    expect(childConsumer.exports.__wpk_fork_table_1).toBe(childProvider.exports.table);
    expect((childConsumer.exports.call as () => number)()).toBe(11);
    expect(childConsumer.exports.__wpk_fork_table_2).toBeInstanceOf(WebAssembly.Table);
    expect(made).toBe(2);
  });

  // Each thread has its own instance of each library, and LLVM's libraries
  // import 36,000 globals.
  it("keeps nothing of the imports but numbers", async () => {
    setFlagsFromString("--expose-gc");
    const collect = runInNewContext("gc") as () => void;
    const module = compileModule(
      `(module (import "env" "cell" (global $cell (mut i32))) (import "env" "base" (global $base i32))
        (export "__wpk_fork_global_1" (global $cell)) (export "__wpk_fork_global_2" (global $base)))`,
      importedGlobalsSection([
        { module: "env", name: "cell", ownerId: 1, typeCode: I32, mutable: true },
        { module: "env", name: "base", ownerId: 2, typeCode: I32 },
      ]));
    const owner = new ForkModuleImports("test");
    const imports = (() => {
      const env = { cell: new WebAssembly.Global({ value: "i32", mutable: true }, 1), base: 5 };
      load(owner, 1, module, { env });
      return new WeakRef(env);
    })();
    // A WeakRef holds its target until the task that made it ends.
    await new Promise((done) => setImmediate(done));
    collect();
    expect(imports.deref()).toBeUndefined();
    const records = new ForkRecordList();
    owner.save(records);
    expect(records.records().map(({ ownerId }) => ownerId)).toEqual([2]);
  });

  // A library's own list does not name them (program/retirement-checks.ts).
  it("records nothing of the imports that a Worker added to a library", () => {
    const module = compileModule(
      `(module (import "env" "base" (global $base i32))
        (import "${RETIREMENT_IMPORT_MODULE}" "${RETIREMENT_IMPORT_CHANNEL}" (global i32))
        (export "__wpk_fork_global_1" (global $base)))`,
      importedGlobalsSection([{ module: "env", name: "base", ownerId: 1, typeCode: I32 }]));
    const owner = new ForkModuleImports("test");
    load(owner, 1, module, { env: { base: 7 }, [RETIREMENT_IMPORT_MODULE]: { [RETIREMENT_IMPORT_CHANNEL]: 8 } });
    const records = new ForkRecordList();
    owner.save(records);
    expect(records.records().map(({ ownerId }) => ownerId)).toEqual([1]);
  });

  it("forgets a module that is unloaded", () => {
    const module = compileModule(`(module (import "env" "base" (global i32)))`,
      importedGlobalsSection([{ module: "env", name: "base", ownerId: 1, typeCode: I32 }]));
    const owner = new ForkModuleImports("test");
    load(owner, 3, module, { env: { base: 5 } });
    expect(() => owner.prepare(3, module, { env: { base: 5 } })).toThrow("module 3 exists already");
    owner.remove(3);
    const records = new ForkRecordList();
    owner.save(records);
    expect(records.records()).toEqual([]);
    load(owner, 3, module, { env: { base: 6 } });
  });

  it("refuses a damaged list of imports", () => {
    const section = importedGlobalsSection([{ module: "env", name: "base", ownerId: 1, typeCode: I32 }]);
    const wat = `(module (import "env" "base" (global i32)))`;
    expect(readForkImports(compileModule(wat, section))).toEqual([
      { table: false, module: "env", name: "base", owner: 1, type: I32, mutable: false },
    ]);
    const refused = (change: (bytes: Uint8Array, view: DataView) => void, bytes = section.slice()): void => {
      change(bytes, new DataView(bytes.buffer));
      expect(() => readForkImports(compileModule(wat, bytes))).toThrow(/is damaged|has version/);
    };
    refused((bytes) => { bytes[0] ^= 1; });
    refused((_, view) => view.setUint16(4, 9, true));
    refused((_, view) => view.setUint32(8, 2, true));
    refused((_, view) => view.setUint32(WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE, 4, true));
    refused((_, view) => view.setUint32(WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE + 4, 0, true));
    refused((_, view) => view.setUint32(WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE + 12, 0xffff_fff0, true));
    refused(() => {}, Uint8Array.of(...section, 0));
  });
});
