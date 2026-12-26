/**
 * The host half of `kandelo.loader.v2` (docs/program-extensions.md, "Side
 * module mapping version 2"): Inspect rows name their import module, a
 * side module's function imports from a provided module (N-API's `napi`)
 * bind from the binding vector, and an import the executable provides
 * binds to the function in its table slot, which the executable does not
 * export. Libc's half (provider selection) runs in the guest and is not
 * exercised here.
 */
import { describe, expect, it, vi } from "vitest";
import { buildDlopenImports } from "../src/worker-main";
import { describeProgramExtensionFailures, isProvidedImportModule, type LoaderVersion } from "../src/program-extensions";
import { processDataView, readProcessBytes, writeProcessBytes } from "../src/process-memory-views";
import {
  LOADER_IMPORT, LOADER_MODULE, LOADER2_ADVANCE, LOADER2_IMPORT, LOADER2_INSPECT, LOADER2_MAP,
  LOADER2_MODULE, LOADER2_REASON, LOADER3_IMPORT, LOADER3_INSPECT_VERSION, LOADER3_MAP_VERSION, LOADER3_MODULE,
  LOADER3_NAME_VERSION,
} from "../src/generated/program-extensions";

// The guest-mapping path allocates its fork archive with mmap requests on
// the Worker's channel. Stand in for the kernel: a bump allocator above the
// fixture's fixed addresses, answered when the host waits.
const kernel = vi.hoisted(() => ({ next: 0 }));
vi.mock("../src/channel-completion-wait", async (importOriginal) => {
  const original = await importOriginal<typeof import("../src/channel-completion-wait")>();
  const abi = await import("../src/generated/abi");
  return {
    ...original,
    waitForChannelCompletion(words: Int32Array, statusIndex: number): void {
      const view = new DataView(words.buffer);
      const base = statusIndex * 4 - abi.CH_STATUS;
      const syscall = view.getInt32(base + abi.CH_SYSCALL, true);
      let result = -38;
      if (syscall === abi.ABI_SYSCALLS.Mmap) {
        const length = Number(view.getBigInt64(base + abi.CH_ARGS + abi.CH_ARG_SIZE, true));
        result = kernel.next;
        kernel.next = (kernel.next + length + 15) & ~15;
        if (kernel.next > words.buffer.byteLength) throw new Error("fixture memory exhausted");
      } else if (syscall === abi.ABI_SYSCALLS.Munmap) {
        result = 0;
      }
      view.setBigInt64(base + abi.CH_RETURN, BigInt(result), true);
      view.setUint32(base + abi.CH_ERRNO, result < 0 ? -result : 0, true);
      Atomics.store(words, statusIndex, abi.CHANNEL_STATUS_COMPLETE);
    },
  };
});

const encoder = new TextEncoder();
const bytes = (text: string) => [...encoder.encode(text)];
const name = (text: string) => [text.length, ...bytes(text)];
const section = (id: number, content: number[]) => [id, content.length, ...content];
const custom = (sectionName: string, content: number[]) => section(0, [...name(sectionName), ...content]);
const HEADER = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

/** An empty `KDS1` index, as wasm-ld writes for a library with no rows. */
const EMPTY_INDEX = [...bytes("KDS1"), 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/**
 * A side module whose start function stores `env.host_value()` at 1024
 * and `napi.napi_value()` at 1028, as an addon built with Node's stock
 * headers imports N-API from `napi`.
 */
const SIDE_MODULE = Uint8Array.from([
  ...HEADER,
  // dylink.0 first: memory and table sizes zero.
  ...custom("dylink.0", [1, 4, 0, 0, 0, 0]),
  ...section(1, [2, 0x60, 0, 1, 0x7f, 0x60, 0, 0]),
  ...section(2, [
    3,
    ...name("env"), ...name("memory"), 0x02, 0x03, 1, 4,
    ...name("env"), ...name("host_value"), 0x00, 0,
    ...name("napi"), ...name("napi_value"), 0x00, 0,
  ]),
  ...section(3, [1, 1]),
  ...section(8, [2]),
  ...section(10, [1, 18,
    0x00,
    0x41, 0x80, 0x08, 0x10, 0x00, 0x36, 0x02, 0x00,
    0x41, 0x84, 0x08, 0x10, 0x01, 0x36, 0x02, 0x00,
    0x0b]),
  ...custom("kandelo.dynsym.v1", EMPTY_INDEX),
]);

/** Two functions for the executable's table slots: 7 and 42. */
const SLOT_FUNCTIONS = Uint8Array.from([
  ...HEADER,
  ...section(1, [1, 0x60, 0, 1, 0x7f]),
  ...section(3, [2, 0, 0]),
  ...section(7, [2, ...name("a"), 0x00, 0, ...name("b"), 0x00, 1]),
  ...section(10, [2, 4, 0x00, 0x41, 7, 0x0b, 4, 0x00, 0x41, 42, 0x0b]),
]);

const PAGE = 65536;
const CHANNEL = 4096;
const RECORD = 8192;
const BINDINGS = 8320;
const NAMES = 8448;
const PATH = 8600;
const PACKET = 16384;
const SOURCE = 32768;
const METADATA = 40960;

const LOADERS = {
  1: [LOADER_MODULE, LOADER_IMPORT],
  2: [LOADER2_MODULE, LOADER2_IMPORT],
  3: [LOADER3_MODULE, LOADER3_IMPORT],
} as const;

function loaderFixture(programLoaderVersion: LoaderVersion | undefined) {
  kernel.next = 2 * PAGE;
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 4, shared: true });
  const table = new WebAssembly.Table({ initial: 4, element: "anyfunc" });
  const slots = new WebAssembly.Instance(new WebAssembly.Module(SLOT_FUNCTIONS)).exports;
  table.set(1, slots.a as WebAssembly.ExportValue as never);
  table.set(2, slots.b as WebAssembly.ExportValue as never);
  // A table-bound executable: its dynamic symbols are table slots only.
  const executable = new WebAssembly.Instance(new WebAssembly.Module(Uint8Array.from(HEADER)));
  const stackPointer = new WebAssembly.Global({ value: "i32", mutable: true }, PAGE);
  const support = buildDlopenImports(
    memory, CHANNEL, 128, () => table, () => stackPointer, () => executable, 4,
    undefined, undefined, undefined, undefined, undefined, undefined, undefined, 1,
    "copied", undefined, undefined, undefined, undefined, undefined, undefined, false,
    undefined, programLoaderVersion,
  );
  const view = processDataView(memory);
  const importFor = (module: string, importName: string) =>
    support.extensionImports[module]![importName] as (packet: number, length: number, action: number) => number;
  const call = (version: LoaderVersion, action: number, fields: readonly number[]): number => {
    fields.forEach((value, index) => view.setUint32(PACKET + index * 4, value, true));
    return importFor(...LOADERS[version])(PACKET, 16, action);
  };
  writeProcessBytes(memory, SOURCE, SIDE_MODULE);
  const path = "/usr/lib/addon.node";
  writeProcessBytes(memory, PATH, encoder.encode(`${path}\0`));
  /** The guest mapping record and binding vector libc builds before MAP. */
  const writeRecord = (rows: readonly { slot: number; definition: string }[]) => {
    let names = NAMES;
    rows.forEach(({ slot, definition }, index) => {
      writeProcessBytes(memory, names, encoder.encode(`${definition}\0`));
      view.setUint32(BINDINGS + index * 12, slot, true);
      view.setUint32(BINDINGS + index * 12 + 4, names, true);
      view.setUint32(BINDINGS + index * 12 + 8, 0, true); // the executable
      names += definition.length + 1;
    });
    view.setUint32(RECORD, BINDINGS, true);
    view.setUint32(RECORD + 4, 0, true);
    view.setUint32(RECORD + 8, rows.length, true);
    view.setUint32(RECORD + 12, 0, true);
    view.setUint32(RECORD + 16, 1, true);
    view.setUint32(RECORD + 20, path.length, true);
    view.setUint32(RECORD + 24, PATH, true);
  };
  const reason = (version: LoaderVersion): string => {
    const length = call(version, LOADER2_REASON, [METADATA, 256, 0, 0]);
    return new TextDecoder().decode(readProcessBytes(memory, METADATA, length));
  };
  return { memory, view, call, writeRecord, reason };
}

/** Decode Inspect's response: counts, dependency names, rows, the index. */
function decodeInspect(response: Uint8Array, withModules: boolean) {
  const view = new DataView(response.buffer, response.byteOffset, response.byteLength);
  let offset = 12;
  const text = () => {
    const length = view.getUint32(offset, true);
    const value = new TextDecoder().decode(response.subarray(offset + 4, offset + 4 + length - 1));
    expect(response[offset + 4 + length - 1]).toBe(0);
    offset += 4 + length;
    return value;
  };
  const rows = Array.from({ length: view.getUint32(0, true) }, () => {
    const kind = view.getUint32(offset, true);
    offset += 4;
    const module = withModules ? text() : undefined;
    return { kind, module, name: text() };
  });
  return { rows, index: [...response.subarray(offset)], indexBytes: view.getUint32(4, true) };
}

describe("kandelo.loader.v2", () => {
  it("names each row's import module and binds a provided module from executable table slots", () => {
    const { memory, view, call, writeRecord } = loaderFixture(2);
    const size = call(2, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024]);
    expect(size).toBe(12 + (4 + 8 + 15) + (4 + 9 + 15) + EMPTY_INDEX.length);
    const inspected = decodeInspect(readProcessBytes(memory, METADATA, size), true);
    expect(inspected.rows).toEqual([
      { kind: 1, module: "env", name: "host_value" },
      { kind: 1, module: "napi", name: "napi_value" },
    ]);
    expect(inspected.index).toEqual(EMPTY_INDEX);
    expect(inspected.indexBytes).toBe(EMPTY_INDEX.length);

    // The guest bound both rows to the executable (provider 0) at its
    // slots; the executable exports neither function.
    writeRecord([{ slot: 1, definition: "host_value" }, { slot: 2, definition: "napi_value" }]);
    const token = call(2, LOADER2_MAP, [SOURCE, SIDE_MODULE.length, RECORD, 0]);
    expect(token).toBeGreaterThan(0);
    expect(call(2, LOADER2_ADVANCE, [token, 0, 0, 0])).toBe(0);
    expect([view.getInt32(1024, true), view.getInt32(1028, true)]).toEqual([7, 42]);
  });

  it("keeps loader v1 rows and export binding for programs that import v1", () => {
    const { memory, call, writeRecord, reason } = loaderFixture(1);
    const size = call(1, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024]);
    // v1 rows carry no module, and `napi` imports get none.
    expect(size).toBe(12 + (4 + 15) + EMPTY_INDEX.length);
    expect(decodeInspect(readProcessBytes(memory, METADATA, size), false).rows).toEqual([
      { kind: 1, module: undefined, name: "host_value" },
    ]);
    // v1 binds an executable symbol by export name, which this executable
    // does not have.
    writeRecord([{ slot: 1, definition: "host_value" }]);
    const token = call(1, LOADER2_MAP, [SOURCE, SIDE_MODULE.length, RECORD, 0]);
    expect(token > 0 ? call(1, LOADER2_ADVANCE, [token, 0, 0, 0]) : token).toBeLessThan(0);
    expect(reason(1)).toContain("host_value has no callable provider");
  });

  it("serves the version the program imports and refuses the other", () => {
    const { call } = loaderFixture(undefined);
    // The first request fixes the version, as the program imports one.
    expect(call(2, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024])).toBeGreaterThan(0);
    expect(call(1, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024])).toBe(-22);
    const declared = loaderFixture(2);
    expect(declared.call(1, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024])).toBe(-22);
  });

  it("admits one loader version per program, as the Rust policy does", () => {
    const loader = (module: string, importName: string) => ({
      imports: [{ module, name: importName, kind: "function" }],
      functions: [{ module, name: importName, signature: { params: [0x7f, 0x7f, 0x7f], results: [0x7f] } }],
    });
    const v1 = loader(LOADER_MODULE, LOADER_IMPORT), v2 = loader(LOADER2_MODULE, LOADER2_IMPORT);
    expect(describeProgramExtensionFailures(v1.imports, v1.functions, [4])).toEqual([]);
    expect(describeProgramExtensionFailures(v2.imports, v2.functions, [4])).toEqual([]);
    expect(describeProgramExtensionFailures(
      [...v1.imports, ...v2.imports], [...v1.functions, ...v2.functions], [4],
    )).toEqual([`artifact mixes ${LOADER_MODULE} with ${LOADER2_MODULE}`]);
    const v3 = loader(LOADER3_MODULE, LOADER3_IMPORT);
    expect(describeProgramExtensionFailures(v3.imports, v3.functions, [4])).toEqual([]);
    expect(describeProgramExtensionFailures(
      [...v2.imports, ...v3.imports], [...v2.functions, ...v3.functions], [4],
    )).toEqual([`artifact mixes ${LOADER2_MODULE} with ${LOADER3_MODULE}`]);
    const abi56 = loader("env", "__wasm_dlopen");
    expect(describeProgramExtensionFailures(
      [...v2.imports, ...abi56.imports], [...v2.functions, ...abi56.functions], [4],
    )).toContain("artifact mixes the ABI-56 loader with the process-owned loader");
    // Only the version's own import name is admitted.
    const crossed = loader(LOADER2_MODULE, LOADER_IMPORT);
    expect(describeProgramExtensionFailures(crossed.imports, crossed.functions, [4])).not.toEqual([]);
  });

  it("answers requests by file version only through v3, and only for a held library", () => {
    const { call } = loaderFixture(3);
    // v3 keeps v2's rows.
    const size = call(3, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024]);
    expect(size).toBe(loaderFixture(2).call(2, LOADER2_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024]));
    expect(call(3, LOADER3_INSPECT_VERSION, [7, METADATA, 1024, 0])).toBe(-2);
    expect(call(3, LOADER3_MAP_VERSION, [7, 0, RECORD, 0])).toBe(-22);
    const older = loaderFixture(2);
    for (const action of [LOADER3_INSPECT_VERSION, LOADER3_MAP_VERSION, LOADER3_NAME_VERSION]) {
      expect(older.call(2, action, [7, METADATA, 4, 0])).toBe(-22);
    }
  });

  it("binds provided modules but never env, relocations or extensions", () => {
    expect(["napi", "wasi_snapshot_preview1"].every(isProvidedImportModule)).toBe(true);
    expect(["env", "GOT.func", "GOT.mem", LOADER2_MODULE, "kandelo.stack.v2"].some(isProvidedImportModule))
      .toBe(false);
  });
});
