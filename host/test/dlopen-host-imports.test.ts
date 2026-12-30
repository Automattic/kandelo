import { describe, expect, it, vi } from "vitest";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  EXTENSION_REQUEST_LIBRARIES,
  EXTENSION_REQUEST_PSYNC_V1,
} from "../src/generated/abi";
import {
  PSYNC_IMPORT, PSYNC_MODULE, PSYNC_MAGIC, PSYNC_VERSION, PSYNC_PACKET_BYTES,
} from "../src/generated/program-extensions";
import { buildDlopenImports, setLibraryReader } from "../src/program/main";
import type { GroupedSideModuleBinding } from "../src/program/dylink";
import { GroupProcessAddressSpace } from "../src/program/process-address-space";
import { processDataView, readProcessBytes, writeProcessBytes } from "../src/program/process-memory-views";
import {
  LOADER_ADVANCE, LOADER_IMPORT, LOADER_INSPECT, LOADER_MAP, LOADER_MODULE, LOADER_RETIRE,
} from "../src/generated/program-extensions";
import { libraryListAnswers } from "./support/library-list";
import { readLibraryFile } from "./support/wasm-reader";

setLibraryReader(readLibraryFile);

type WasmPointer = number | bigint;

type DlopenImport = (
  bytesPtr: WasmPointer,
  bytesLen: number,
  namePtr: WasmPointer,
  nameLen: number,
) => number;

type DlsymImport = (
  handle: number,
  namePtr: WasmPointer,
  nameLen: number,
) => number;

type DlerrorImport = (bufPtr: WasmPointer, bufMax: number) => number;

type DlopenPrepareImport = (
  bytesPtr: WasmPointer,
  bytesLen: number,
  namePtr: WasmPointer,
  nameLen: number,
  flags: number,
) => number;

type DlopenNextImport = (transaction: number) => number;
type DlopenCommitImport = (transaction: number) => number;

function groupedImports(
  sideModule?: Omit<GroupedSideModuleBinding, "memory" | "root" | "scratch" | "replica">,
  completeKernelMmap = false,
) {
  const page = 65536, root = page, channelOffset = 4096;
  const memory = new WebAssembly.Memory({ initial: 16, maximum: 16, shared: true });
  const words = new Uint32Array(memory.buffer);
  words[root / 4] = 4;
  for (let i = 0; i < 4; i++) words[root / 4 + 16 + i] = (4 + 2 * i) * page | 3;
  const source = new GroupProcessAddressSpace({ memory, root, maximumPages: 4, assertLive: () => {} });
  const table = new WebAssembly.Table({ initial: 1, element: "anyfunc" });
  const sp = new WebAssembly.Global({ value: "i32", mutable: true }, 32768);
  // (module (global (export "data") i32 (i32.const 1234)))
  const instance = new WebAssembly.Instance(new WebAssembly.Module(Uint8Array.from(Buffer.from(
    "0061736d010000000607017f0041d2090b07080104646174610300", "hex"))));
  // Pages 0 and 1 hold the channel, the root, and the caller's bytes. Archive
  // blocks land in the two remaining mapped pages. A real kernel answers this
  // wait; the fixture completes mmap, munmap and the list of libraries.
  const answerList = libraryListAnswers(source);
  let nextMapping = 2 * page;
  const syscalls: number[] = [];
  const wait = vi.fn((address: number, expected: number) => {
    if (!completeKernelMmap) throw new Error("Unexpected grouped loader IPC");
    if (address !== channelOffset + CH_STATUS || expected !== CHANNEL_STATUS_PENDING) {
      throw new Error(`unexpected grouped wait ${address} expected ${expected}`);
    }
    const view = processDataView(source);
    const syscall = view.getInt32(channelOffset + CH_SYSCALL, true);
    syscalls.push(syscall);
    const requested = Number(view.getBigInt64(channelOffset + CH_ARGS + CH_ARG_SIZE, true));
    let result = -1;
    if (syscall === ABI_SYSCALLS.Mmap) {
      nextMapping = (nextMapping + 15) & ~15;
      if (requested < 0 || nextMapping < 2 * page || nextMapping + requested > 4 * page) {
        throw new Error(`grouped mmap of ${requested} bytes at ${nextMapping} leaves the fixture pages`);
      }
      result = nextMapping;
      nextMapping += requested;
    } else if (syscall === ABI_SYSCALLS.Munmap) {
      result = 0;
    } else if (syscall === EXTENSION_REQUEST_LIBRARIES) {
      const [buffer, size, op, argument, after] = Array.from({ length: 5 }, (_, index) =>
        Number(view.getBigInt64(channelOffset + CH_ARGS + index * CH_ARG_SIZE, true)));
      result = answerList(buffer!, size!, op!, argument!, after!);
    }
    view.setBigInt64(channelOffset + CH_RETURN, BigInt(result), true);
    view.setUint32(channelOffset + CH_ERRNO, result < 0 ? 38 : 0, true);
    source.atomicStoreI32(address, CHANNEL_STATUS_COMPLETE);
    return 1;
  });
  const support = buildDlopenImports(source, channelOffset, 128, () => table, () => sp, () => instance,
    4, undefined, undefined, undefined, undefined, undefined, undefined, undefined, 100,
    "copied", undefined, undefined, undefined, wait, sideModule && {
      memory, root, scratch: root + 4, replica: root + 8, ...sideModule,
    });
  return { source, wait, support, page, memory, syscalls };
}

describe("grouped loader metadata", () => {
  it("negotiates psync on the worker without a syscall or a contiguous page assumption", () => {
    const { source, wait, support, page } = groupedImports();
    const negotiate = support.extensionImports[PSYNC_MODULE][PSYNC_IMPORT] as
      (info: WasmPointer, capacity: number, flags: number) => number;
    const pointer = page - 4;
    expect(negotiate(pointer, PSYNC_PACKET_BYTES, 1)).toBe(-22);
    expect(negotiate(pointer, PSYNC_PACKET_BYTES - 1, 0)).toBe(-105);
    expect(negotiate(0, PSYNC_PACKET_BYTES, 0)).toBe(-14);
    expect(negotiate(pointer, PSYNC_PACKET_BYTES, 0)).toBe(PSYNC_PACKET_BYTES);
    const packet = readProcessBytes(source, pointer, PSYNC_PACKET_BYTES);
    const wire = new DataView(packet.buffer, packet.byteOffset, packet.byteLength);
    expect([0, 4, 8].map((offset) => wire.getUint32(offset, true)))
      .toEqual([PSYNC_MAGIC, PSYNC_VERSION, EXTENSION_REQUEST_PSYNC_V1]);
    expect(wait).not.toHaveBeenCalled();
  });

  it("keeps the main namespace and reads split symbol names without IPC", () => {
    const { source, wait, support, page } = groupedImports();
    const main = (support.imports.__wasm_dlopen as DlopenImport)(0, 0, 0, 0);
    expect(main).toBe(1);
    writeProcessBytes(source, page - 2, new TextEncoder().encode("data"));
    expect((support.imports.__wasm_dlsym as DlsymImport)(main, page - 2, 4)).toBe(1234);
    expect(support.libraries.generation()).toBe(0);
    expect(wait).not.toHaveBeenCalled();
  });
  it("copies loader errors through split output pages", () => {
    const { source, wait, support, page } = groupedImports();
    writeProcessBytes(source, page - 2, new TextEncoder().encode("missing"));
    expect((support.imports.__wasm_dlsym as DlsymImport)(1, page - 2, 7)).toBe(0);
    const length = (support.imports.__wasm_dlerror as DlerrorImport)(page - 2, 128);
    expect(new TextDecoder().decode(readProcessBytes(source, page - 2, length))).toBe("symbol not found: missing");
    expect(wait).not.toHaveBeenCalled();
  });
  it("refuses a side module without the grouped binding before allocation and releases the loader lease", () => {
    const { source, wait, support, page } = groupedImports();
    writeProcessBytes(source, page - 2, STAGED_CTOR_SIDE_MODULE);
    writeProcessBytes(source, 8192, new TextEncoder().encode("side.so"));
    expect((support.imports.__wasm_dlopen as DlopenImport)(page - 2, STAGED_CTOR_SIDE_MODULE.length, 8192, 7)).toBe(0);
    const length = (support.imports.__wasm_dlerror as DlerrorImport)(16384, 256);
    expect(new TextDecoder().decode(readProcessBytes(source, 16384, length))).toContain("this grouped loader has no side-module binding");
    expect((support.imports.__wasm_dlopen as DlopenImport)(0, 0, 0, 0)).toBe(1);
    expect(support.libraries.generation()).toBe(0);
    expect(wait).not.toHaveBeenCalled();
  });
  it("loads any side module through its variant and refuses one without a variant before allocation", () => {
    const resolveVariant = vi.fn((name: string) => {
      if (name === "/usr/lib/libmissing.so") throw new Error(`${name}: no grouped variant`);
      return withGroupedDeclaration(GROUPED_NODE_SIDE_MODULE);
    });
    const { source, support, page, syscalls } = groupedImports({ resolveVariant }, true);
    const marker = new TextEncoder().encode("marker");
    for (const name of ["/usr/lib/libnode-amaro.so", "/usr/lib/scummvm/libsky.so"]) {
      writeProcessBytes(source, page - 2, GROUPED_NODE_SIDE_MODULE);
      writeProcessBytes(source, 8192, new TextEncoder().encode(name));
      const handle = (support.imports.__wasm_dlopen as DlopenImport)(
        page - 2, GROUPED_NODE_SIDE_MODULE.length, 8192, name.length,
      );
      expect(handle, name).toBeGreaterThan(1);
      writeProcessBytes(source, page - 2, marker);
      expect((support.imports.__wasm_dlsym as DlsymImport)(handle, page - 2, marker.length)).toBe(7);
    }
    expect(resolveVariant).toHaveBeenCalledTimes(2);
    const loadingSyscalls = syscalls.length;
    expect(loadingSyscalls).toBeGreaterThan(0);
    const known = [ABI_SYSCALLS.Mmap, ABI_SYSCALLS.Munmap, EXTENSION_REQUEST_LIBRARIES];
    expect(syscalls.filter((syscall) => !known.includes(syscall))).toEqual([]);
    const missing = "/usr/lib/libmissing.so";
    writeProcessBytes(source, page - 2, STAGED_CTOR_SIDE_MODULE);
    writeProcessBytes(source, 8192, new TextEncoder().encode(missing));
    expect((support.imports.__wasm_dlopen as DlopenImport)(
      page - 2, STAGED_CTOR_SIDE_MODULE.length, 8192, missing.length,
    )).toBe(0);
    const length = (support.imports.__wasm_dlerror as DlerrorImport)(16384, 256);
    expect(new TextDecoder().decode(readProcessBytes(source, 16384, length))).toBe(`${missing}: no grouped variant`);
    expect(resolveVariant).toHaveBeenCalledTimes(3);
    // Nothing was mapped for the refused module.
    expect(syscalls.length).toBe(loadingSyscalls);
  });

  it("maps a guest-selected grouped library through its installed variant", () => {
    const bytes = withCustomSection(GROUPED_NODE_SIDE_MODULE, "kandelo.dynsym.v1",
      Uint8Array.of(75, 68, 83, 49, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0));
    const missing = "/usr/lib/libmissing.so";
    const resolveVariant = vi.fn((name: string) => {
      if (name === missing) throw new Error(`${name}: no grouped variant`);
      return withGroupedDeclaration(bytes);
    });
    const { source, support, page, syscalls } = groupedImports({ resolveVariant }, true);
    const map = support.extensionImports[LOADER_MODULE]![LOADER_IMPORT] as
      (packet: number, length: number, action: number) => number;
    const record = 8192;
    const packet = 16384;
    const ordinary = 32768;
    const pathname = page - 2;
    const view = processDataView(source);
    const call = (action: number, fields: readonly number[]): number => {
      fields.forEach((value, index) => view.setUint32(packet + index * 4, value, true));
      return map(packet, 16, action);
    };
    const path = "/usr/lib/libnode-amaro.so";
    writeProcessBytes(source, ordinary, bytes);
    writeProcessBytes(source, pathname, new TextEncoder().encode(path + "\0"));
    view.setUint32(record + 16, 1, true);
    view.setUint32(record + 20, path.length, true);
    view.setUint32(record + 24, pathname, true);
    // Too little room answers the size to offer, and writes nothing. The host
    // keeps the module for the second request.
    const compile = vi.spyOn(WebAssembly, "Module");
    expect(call(LOADER_INSPECT, [ordinary, bytes.length, page + 4096, 27])).toBe(28);
    expect([...readProcessBytes(source, page + 4096, 28)]).toEqual(new Array(28).fill(0));
    expect(call(LOADER_INSPECT, [ordinary, bytes.length, page + 4096, 256])).toBe(28);
    expect(compile).toHaveBeenCalledTimes(1);
    compile.mockRestore();
    const token = call(LOADER_MAP, [ordinary, bytes.length, record, 0]);
    expect(token).toBeGreaterThan(0);
    expect(call(LOADER_ADVANCE, [token, 0, 0, 0])).toBe(0);
    expect(resolveVariant).toHaveBeenCalledExactlyOnceWith(path, bytes);
    expect(support.readForkState().libraries).toHaveLength(1);
    expect(call(LOADER_RETIRE, [record, 0, 0, 0])).toBe(0);
    expect(support.readForkState().libraries).toHaveLength(0);

    // Any library loads through its installed variant (no name list); one
    // without a variant is refused before anything is mapped.
    writeProcessBytes(source, pathname, new TextEncoder().encode(missing + "\0"));
    view.setUint32(record + 16, 2, true);
    view.setUint32(record + 20, missing.length, true);
    const syscallCount = syscalls.length;
    const rejected = call(LOADER_MAP, [ordinary, bytes.length, record, 0]);
    expect(rejected > 0 ? call(LOADER_ADVANCE, [rejected, 0, 0, 0]) : rejected).toBeLessThan(0);
    expect(resolveVariant).toHaveBeenCalledTimes(2);
    expect(resolveVariant).toHaveBeenLastCalledWith(missing, bytes);
    // Only the list is told, which is as before.
    expect(syscalls.slice(syscallCount)).toEqual([EXTENSION_REQUEST_LIBRARIES]);
  });
});

function withGroupedDeclaration(bytes: Uint8Array): Uint8Array {
  return withCustomSection(bytes, "kandelo.memory-group", new Uint8Array());
}

function withCustomSection(bytes: Uint8Array, sectionName: string, content: Uint8Array): Uint8Array {
  const name = new TextEncoder().encode(sectionName);
  const payload = new Uint8Array(1 + name.length + content.length);
  payload[0] = name.length;
  payload.set(name, 1);
  payload.set(content, 1 + name.length);
  const section = new Uint8Array(2 + payload.length);
  section[0] = 0;
  section[1] = payload.length;
  section.set(payload, 2);
  const out = new Uint8Array(bytes.length + section.length);
  out.set(bytes, 0);
  out.set(section, bytes.length);
  return out;
}

const GROUPED_NODE_SIDE_MODULE = Uint8Array.from(Buffer.from(
  "0061736d01000000000f0864796c696e6b2e3001040000000001230660017f017f60027f7f0060057f7f7e7f7f017f60017f0060047f7f7f7f017f600000026402176b616e64656c6f2e6d656d6f72792d67726f75702e7633066d656d6f7279020301101e6b616e64656c6f2e6d656d6f72792d67726f75702d67726f7774682e76311e5f5f6b616e64656c6f5f6d656d6f72795f67726f75705f67726f775f7631000003060501020304050615047f0141000b7f0141000b7f0141000b7f0141000b07950109095f5f766d5f726f6f7403000c5f5f766d5f7363726174636803010c5f5f766d5f7265706c6963610302066d61726b657203030f5f5f766d5f636865636b706f696e740001125f5f766d5f776f726b65725f77616974333200020f5f5f766d5f696e697469616c697a6500030e5f5f766d5f686f73745f7370616e0004145f5f766d5f736964655f696e697469616c697a6500050a180502000b040041000b02000b040041000b0600410724030b",
  "hex",
));

const STAGED_CTOR_SIDE_MODULE = Uint8Array.from(
  Buffer.from(
    "0061736d01000000"
      + "000f0864796c696e6b2e30010400000000"
      + "010401600000"
      + "03020100"
      + "071501115f5f7761736d5f63616c6c5f63746f72730000"
      + "0a040102000b",
    "hex",
  ),
);

function createImports(ptrWidth: 4 | 8): {
  memory: WebAssembly.Memory;
  pointer: (value: number) => WasmPointer;
  dlopen: DlopenImport;
  dlsym: DlsymImport;
  dlerror: DlerrorImport;
} {
  const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
  const table = new WebAssembly.Table({ initial: 1, element: "anyfunc" });
  const stackPointer = new WebAssembly.Global(
    { value: ptrWidth === 8 ? "i64" : "i32", mutable: true },
    ptrWidth === 8 ? 32_768n : 32_768,
  );
  const support = buildDlopenImports(
    memory,
    4_096,
    128,
    () => table,
    () => stackPointer,
    () => undefined,
    ptrWidth,
    undefined,
    undefined,
    false,
  );
  const pointer = (value: number): WasmPointer => ptrWidth === 8 ? BigInt(value) : value;

  return {
    memory,
    pointer,
    dlopen: support.imports.__wasm_dlopen as DlopenImport,
    dlsym: support.imports.__wasm_dlsym as DlsymImport,
    dlerror: support.imports.__wasm_dlerror as DlerrorImport,
  };
}

describe("dlopen host import pointer widths", () => {
  it("keeps a borrowed vfork child's loader view read-only", () => {
    const memory = new WebAssembly.Memory({
      initial: 2,
      maximum: 2,
      shared: true,
    });
    const table = new WebAssembly.Table({ initial: 1, element: "anyfunc" });
    const stackPointer = new WebAssembly.Global(
      { value: "i32", mutable: true },
      32_768,
    );
    const archiveControlAddr = 128;
    const support = buildDlopenImports(
      memory,
      4_096,
      archiveControlAddr,
      () => table,
      () => stackPointer,
      () => undefined,
      4,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
      2,
      "borrowed",
    );
    const controlBefore = new Uint8Array(
      new Uint8Array(memory.buffer, archiveControlAddr - 32, 32),
    );

    expect(support.libraries.generation()).toBe(0);
    expect(() => support.acquireArchiveReader()).toThrow(
      "cannot acquire the dynamic-loader archive reader",
    );
    expect(() => support.resetForkChildLock()).toThrow(
      "cannot reset the parent's dynamic-loader lock",
    );
    expect(() => (
      support.imports.__wasm_dlopen_main as () => number
    )()).toThrow(
      "borrowed vfork child cannot call __wasm_dlopen_main",
    );
    expect(new Uint8Array(memory.buffer, archiveControlAddr - 32, 32)).toEqual(
      controlBefore,
    );
  });

  it.each([4, 8] as const)(
    "reads memory%d pointers without changing int handles, lengths, or results",
    (ptrWidth) => {
      const { memory, pointer, dlopen, dlsym, dlerror } = createImports(ptrWidth);
      const bytes = new Uint8Array(memory.buffer);
      const invalidModule = new Uint8Array([0, 1, 2, 3]);
      const libraryName = new TextEncoder().encode("libinvalid.so");
      const symbolName = new TextEncoder().encode("missing_symbol");
      const moduleOffset = 256;
      const libraryNameOffset = 512;
      const symbolNameOffset = 768;
      const errorOffset = 1_024;
      bytes.set(invalidModule, moduleOffset);
      bytes.set(libraryName, libraryNameOffset);
      bytes.set(symbolName, symbolNameOffset);

      // Pointer arguments follow the memory width, but dlopen.c declares all
      // lengths, handles, and results as int for both targets.
      expect(dlopen(pointer(0), 0, pointer(0), 0)).toBe(1);
      expect(dlopen(
        pointer(moduleOffset),
        invalidModule.length,
        pointer(libraryNameOffset),
        libraryName.length,
      )).toBe(0);
      expect(dlsym(0, pointer(symbolNameOffset), symbolName.length)).toBe(0);

      const errorLength = dlerror(pointer(errorOffset), 128);
      expect(errorLength).toBeGreaterThan(0);
      expect(new TextDecoder().decode(bytes.subarray(errorOffset, errorOffset + errorLength)))
        .toBe("symbol not found: missing_symbol");
    },
  );

  it("rejects a memory64 pointer that JavaScript cannot represent exactly", () => {
    const { pointer, dlopen } = createImports(8);
    const unsafePointer = BigInt(Number.MAX_SAFE_INTEGER) + 1n;

    expect(() => dlopen(unsafePointer, 1, pointer(0), 0))
      .toThrow("__wasm_dlopen bytes: pointer exceeds JavaScript's exact address range");
    // The checked failure must still release the process-wide dlopen lock.
    expect(dlopen(pointer(0), 0, pointer(0), 0)).toBe(1);
  });

  it("requires the BigInt representation supplied by memory64 imports", () => {
    const { pointer, dlopen } = createImports(8);

    expect(() => dlopen(0, 1, pointer(0), 0))
      .toThrow("__wasm_dlopen bytes: expected an exact memory64 pointer");
    expect(dlopen(pointer(0), 0, pointer(0), 0)).toBe(1);
  });

  it("unsigned-normalizes a signed memory32 high-bit pointer", () => {
    const { pointer, dlopen } = createImports(4);

    expect(() => dlopen(-1, 1, pointer(0), 0))
      .toThrow(
        "__wasm_dlopen bytes: memory range [4294967295, 4294967296) " +
          "exceeds 65536 bytes",
      );
    expect(dlopen(pointer(0), 0, pointer(0), 0)).toBe(1);
  });

  it("rejects a memory32 range that crosses the end of linear memory", () => {
    const { memory, pointer, dlopen } = createImports(4);

    expect(() => dlopen(pointer(memory.buffer.byteLength - 1), 2, pointer(0), 0))
      .toThrow(/__wasm_dlopen bytes: memory range .* exceeds 65536 bytes/);
    expect(dlopen(pointer(0), 0, pointer(0), 0)).toBe(1);
  });

  it("retains the loader lease after a premature explicit staged commit", () => {
    const channelOffset = 4_096;
    const archiveControlAddr = 128;
    const memory = new WebAssembly.Memory({
      initial: 2,
      maximum: 2,
      shared: true,
    });
    const table = new WebAssembly.Table({ initial: 1, element: "anyfunc" });
    const stackPointer = new WebAssembly.Global(
      { value: "i32", mutable: true },
      32_768,
    );
    const support = buildDlopenImports(
      memory,
      channelOffset,
      archiveControlAddr,
      () => table,
      () => stackPointer,
      () => undefined,
      4,
      undefined,
      undefined,
      false,
    );
    const prepare = support.imports
      .__wasm_dlopen_prepare as DlopenPrepareImport;
    const next = support.imports.__wasm_dlopen_next as DlopenNextImport;
    const commit = support.imports.__wasm_dlopen_commit as DlopenCommitImport;
    const moduleOffset = 8_192;
    const nameOffset = 8_512;
    const name = new TextEncoder().encode("libstaged-lease.so");
    const bytes = new Uint8Array(memory.buffer);
    bytes.set(STAGED_CTOR_SIDE_MODULE, moduleOffset);
    bytes.set(name, nameOffset);

    let nextMapping = 16_384;
    const answerList = libraryListAnswers(memory);
    const wait = vi.spyOn(Atomics, "wait").mockImplementation(
      (array, index, expected) => {
        if (Atomics.load(array, index) !== expected) return "not-equal";
        if (
          array.buffer !== memory.buffer
          || index !== (channelOffset + CH_STATUS) / 4
          || expected !== CHANNEL_STATUS_PENDING
        ) {
          throw new Error("unexpected Atomics.wait in staged-loader test");
        }
        const view = new DataView(memory.buffer);
        const syscall = view.getInt32(channelOffset + CH_SYSCALL, true);
        const argument = (index: number) => Number(view.getBigInt64(channelOffset + CH_ARGS + index * CH_ARG_SIZE, true));
        const result = syscall === ABI_SYSCALLS.Mmap
          ? nextMapping
          : syscall === ABI_SYSCALLS.Munmap
            ? 0
            : syscall === EXTENSION_REQUEST_LIBRARIES
              ? answerList(argument(0), argument(1), argument(2), argument(3), argument(4))
              : -1;
        if (syscall === ABI_SYSCALLS.Mmap) nextMapping += 8_192;
        view.setBigInt64(channelOffset + CH_RETURN, BigInt(result), true);
        view.setUint32(
          channelOffset + CH_ERRNO,
          result < 0 ? 38 : 0,
          true,
        );
        Atomics.store(array, index, CHANNEL_STATUS_COMPLETE);
        return "ok";
      },
    );

    try {
      const transaction = prepare(
        moduleOffset,
        STAGED_CTOR_SIDE_MODULE.length,
        nameOffset,
        name.length,
        0x100,
      );
      expect(transaction).toBeGreaterThan(0);

      const entry = next(transaction);
      expect(entry).toBeGreaterThan(0);
      // Once `next` has issued an entry, commit must wait for ordinary Wasm
      // to execute it. This is a truthful misuse failure, not cancellation.
      expect(commit(transaction)).toBe(0);
      const loaderOwner = new Int32Array(
        memory.buffer,
        archiveControlAddr - 24,
        1,
      );
      expect(loaderOwner[0]).toBe(1);

      (table.get(entry) as () => void)();
      expect(next(transaction)).toBe(0);
      expect(commit(transaction)).toBeGreaterThan(0);
      expect(loaderOwner[0]).toBe(0);
    } finally {
      wait.mockRestore();
    }
  });
});
