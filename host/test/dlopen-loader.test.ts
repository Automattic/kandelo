/**
 * The host half of `kandelo.loader.v3` (docs/program-extensions.md, "Side
 * module mapping"): Inspect rows name their import module, a
 * side module's function imports from a provided module (N-API's `napi`)
 * bind from the binding vector, and an import the executable provides
 * binds to the function in its table slot, which the executable does not
 * export. Libc's half (provider selection) runs in the guest and is not
 * exercised here.
 */
import { describe, expect, it, vi } from "vitest";
import { buildDlopenImports, setLibraryReader } from "../src/program/main";
import { processDataView, readProcessBytes, writeProcessBytes } from "../src/program/process-memory-views";
import {
  LOADER_IMPORT, LOADER_INSPECT, LOADER_INSPECT_VERSION, LOADER_MAP, LOADER_MAP_VERSION, LOADER_MODULE,
  LOADER_REASON,
} from "../src/generated/program-extensions";
import { INIT_MEMORY_EXPORT } from "../src/generated/abi";
import { libraryListAnswers } from "./support/library-list";
import { readLibraryFile } from "./support/wasm-reader";

setLibraryReader(readLibraryFile);

// The guest-mapping path sends requests on the Worker's channel. Stand in for
// the kernel: a bump allocator above the fixture's fixed addresses and a list of
// libraries, answered when the host waits.
const kernel = vi.hoisted(() => ({
  next: 0, libraries: (..._args: [number, number, number, number, number]): number => -38,
}));
vi.mock("../src/program/channel-completion-wait", async (importOriginal) => {
  const original = await importOriginal<typeof import("../src/program/channel-completion-wait")>();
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
        if (kernel.next > CHANNEL - PAGE) throw new Error("fixture memory exhausted");
      } else if (syscall === abi.ABI_SYSCALLS.Munmap) {
        result = 0;
      } else if (syscall === abi.EXTENSION_REQUEST_LIBRARIES) {
        const argument = (index: number) => Number(view.getBigInt64(base + abi.CH_ARGS + index * abi.CH_ARG_SIZE, true));
        result = kernel.libraries(argument(0), argument(1), argument(2), argument(3), argument(4));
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

const MEMORY_PAGES = 7;

/** An empty `KDS1` index, as wasm-ld writes for a library with no rows. */
const EMPTY_INDEX = [...bytes("KDS1"), 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/**
 * A side module that fills its memory with `env.host_value()` at 1024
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
    ...name("env"), ...name("memory"), 0x02, 0x03, 1, MEMORY_PAGES,
    ...name("env"), ...name("host_value"), 0x00, 0,
    ...name("napi"), ...name("napi_value"), 0x00, 0,
  ]),
  ...section(3, [1, 1]),
  ...section(7, [1, ...name(INIT_MEMORY_EXPORT), 0x00, 2]),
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
const CHANNEL = 5 * PAGE;
const RECORD = 8192;
const BINDINGS = 8320;
const NAMES = 8448;
const PATH = 8600;
const PACKET = 16384;
const SOURCE = 32768;
const METADATA = 40960;

function loaderFixture() {
  kernel.next = 2 * PAGE;
  const memory = new WebAssembly.Memory({ initial: MEMORY_PAGES, maximum: MEMORY_PAGES, shared: true });
  kernel.libraries = libraryListAnswers(memory);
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
  );
  const view = processDataView(memory);
  const map = support.extensionImports[LOADER_MODULE]![LOADER_IMPORT] as
    (packet: number, length: number, action: number) => number;
  const call = (action: number, fields: readonly number[]): number => {
    fields.forEach((value, index) => view.setUint32(PACKET + index * 4, value, true));
    return map(PACKET, 16, action);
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
  const reason = (): string => {
    const length = call(LOADER_REASON, [METADATA, 256, 0, 0]);
    return new TextDecoder().decode(readProcessBytes(memory, METADATA, length));
  };
  return { memory, view, call, writeRecord, reason };
}

/** Decode Inspect's response: counts, dependency names, rows, the index. */
function decodeInspect(response: Uint8Array) {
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
    return { kind, module: text(), name: text() };
  });
  return { rows, index: [...response.subarray(offset)], indexBytes: view.getUint32(4, true) };
}

describe("the host's part of the loader", () => {
  it("names each row's import module and binds a provided module from executable table slots", () => {
    const { memory, view, call, writeRecord } = loaderFixture();
    const size = call(LOADER_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024]);
    expect(size).toBe(12 + (4 + 8 + 15) + (4 + 9 + 15) + EMPTY_INDEX.length);
    const inspected = decodeInspect(readProcessBytes(memory, METADATA, size));
    expect(inspected.rows).toEqual([
      { kind: 1, module: "env", name: "host_value" },
      { kind: 1, module: "napi", name: "napi_value" },
    ]);
    expect(inspected.index).toEqual(EMPTY_INDEX);
    expect(inspected.indexBytes).toBe(EMPTY_INDEX.length);

    // The guest bound both rows to the executable (provider 0) at its
    // slots; the executable exports neither function.
    writeRecord([{ slot: 1, definition: "host_value" }, { slot: 2, definition: "napi_value" }]);
    // The table has four slots, and this library needs none.
    expect(call(LOADER_MAP, [SOURCE, SIDE_MODULE.length, RECORD, 6])).toBe(0);
    expect([PACKET + 4, PACKET + 8, PACKET + 12].map((at) => view.getUint32(at, true))).toEqual([6, 0, 6]);
    expect([view.getInt32(1024, true), view.getInt32(1028, true)]).toEqual([7, 42]);
  });

  it("says why a binding has no function", () => {
    const { call, writeRecord, reason } = loaderFixture();
    expect(call(LOADER_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024])).toBeGreaterThan(0);
    // Slot 3 is empty.
    writeRecord([{ slot: 3, definition: "host_value" }, { slot: 2, definition: "napi_value" }]);
    expect(call(LOADER_MAP, [SOURCE, SIDE_MODULE.length, RECORD, 0])).toBe(-22);
    expect(reason()).toContain("host_value has no callable provider");
    expect(reason()).toBe("");
  });

  it("refuses requests outside the program's memory", () => {
    const { call } = loaderFixture();
    expect(call(LOADER_INSPECT, [4 * PAGE - 1, 2, METADATA, 1024])).toBe(-22);
    expect(call(LOADER_INSPECT, [0xffff_ffff, 1, METADATA, 1024])).toBe(-22);
    // The refusal gave the loader's lock back.
    expect(call(LOADER_INSPECT, [SOURCE, SIDE_MODULE.length, METADATA, 1024])).toBeGreaterThan(0);
  });

  it("answers requests by file version only for a held library", () => {
    const { call } = loaderFixture();
    expect(call(LOADER_INSPECT_VERSION, [7, METADATA, 1024, 0])).toBe(-2);
    expect(call(LOADER_MAP_VERSION, [7, 0, RECORD, 0])).toBe(-22);
  });
});
