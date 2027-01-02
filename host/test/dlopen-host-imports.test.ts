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
  LOADER_ADVANCE, LOADER_IMPORT, LOADER_INSPECT, LOADER_MAP, LOADER_MODULE, LOADER_REASON, LOADER_RETIRE,
} from "../src/generated/program-extensions";
import { libraryListAnswers } from "./support/library-list";
import { readLibraryFile } from "./support/wasm-reader";

setLibraryReader(readLibraryFile);

type WasmPointer = number | bigint;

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
    const length = call(LOADER_REASON, [page + 4096, 256, 0, 0]);
    expect(new TextDecoder().decode(readProcessBytes(source, page + 4096, length))).toBe(`${missing}: no grouped variant`);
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

describe("the loader in a vfork child", () => {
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
    const map = support.extensionImports[LOADER_MODULE]![LOADER_IMPORT] as
      (packet: number, length: number, action: number) => number;
    expect(() => map(4_096, 16, LOADER_INSPECT)).toThrow("borrowed vfork child cannot acquire");
    expect(new Uint8Array(memory.buffer, archiveControlAddr - 32, 32)).toEqual(
      controlBefore,
    );
  });
});
