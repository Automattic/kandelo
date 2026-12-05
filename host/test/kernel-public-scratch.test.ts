import * as G from "../src/generated/program-extensions";
import { GroupProcessAddressSpace, LinearProcessAddressSpace } from "../src/process-address-space";
import { recordComparisonMemoryShape } from "../src/process-snapshot-comparator";
import { describe, expect, it, vi } from "vitest";

import {
  IOCTL_REQUESTS,
  SELECT_FD_SET_BYTES,
  SELECT_FD_SETSIZE,
  STRUCT_SIZE_WASM_POLL_FD,
  STRUCT_SIZE_WPK_DRM_MODE_MODEINFO,
} from "../src/generated/abi";
import {
  createWasmPosixKernelTestHarness,
  WasmPosixKernel,
} from "../src/kernel";
import { QOP_GET_ERROR, QOP_FINISH, QOP_PROGRAM_JOURNAL_BARRIER, QOP_PROGRAM_JOURNAL, QOP_PROGRAM_CAPTURE } from "../src/webgl/ops";
import {markRendererReset,rendererLost} from "../src/webgl/renderer-loss";
import {NativeGlFault} from "../src/webgl/native-recovery";
import {NativeContextReset} from "../src/webgl/native-batch";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import { KernelReentrantEntryError } from "../src/kernel-entry-gate";
import type { HostDiagnostic } from "../src/host-diagnostic";

function hostileBytes(length: number, reportedLength = 1): Uint8Array {
  class HostileBytes extends Uint8Array {}
  const bytes = new HostileBytes(length);
  Object.defineProperties(bytes, {
    buffer: { get: () => new ArrayBuffer(reportedLength) },
    byteOffset: { get: () => 0 },
    byteLength: { get: () => reportedLength },
    length: { get: () => reportedLength },
    subarray: { value: () => bytes },
  });
  return bytes;
}

function kernelHarness(
  exports: Record<string, unknown>,
  pointerWidth: 4 | 8 = 4,
  io: Record<string, unknown> = {},
  callbacks: Record<string, unknown> = {},
): {
  kernel: WasmPosixKernel & Record<string, any>;
  memory: WebAssembly.Memory;
} {
  const memory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  recordComparisonMemoryShape(memory, 4, false, 2);
  const kernel = createWasmPosixKernelTestHarness({
    io: io as any,
    callbacks: callbacks as any,
    memory,
    pointerWidth,
    instance: createKernelScratchTestInstance(
      pointerWidth,
      memory,
      () => exports,
      (capacity) => {
        const allocator = exports.kernel_alloc_scratch;
        if (typeof allocator !== "function") {
          throw new Error("missing test implementation for kernel_alloc_scratch");
        }
        return Reflect.apply(allocator, undefined, [capacity]) as number | bigint;
      },
    ),
  }) as WasmPosixKernel & Record<string, any>;
  return { kernel, memory };
}

function fullKernelHarness(
  io: Record<string, unknown> = {},
  callbacks: Record<string, unknown> = {},
  pointerWidth: 4 | 8 = 4,
  suppliedMemory?: WebAssembly.Memory,
): {
  kernel: WasmPosixKernel & Record<string, any>;
  memory: WebAssembly.Memory;
} {
  const memory = suppliedMemory
    ?? new WebAssembly.Memory({ initial: 2, maximum: 2 });
  if (!suppliedMemory) recordComparisonMemoryShape(memory, 4, false, 2);
  const kernel = createWasmPosixKernelTestHarness({
    io: io as any,
    callbacks: callbacks as any,
    memory,
    instance: createKernelScratchTestInstance(
      pointerWidth,
      memory,
      () => ({}),
      () => pointerWidth === 8 ? 4096n : 4096,
    ),
    pointerWidth,
  }) as WasmPosixKernel & Record<string, any>;
  return { kernel, memory };
}

describe("Rust-lent process snapshot comparisons", () => {
  it("requests an owned read for unknown metadata only after validating both full ranges", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1 });
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessMemory: () => processMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    expect(imports.env.host_proc_compare_bytes(7, 0n, 4096, 64)).toBe(2);
    expect(imports.env.host_proc_compare_bytes(7, 65535n, 4096, 64)).toBe(-14);
    expect(imports.env.host_proc_compare_bytes(7, 0n, 131071, 64)).toBe(-14);
  });

  it("does not turn an authenticated descriptor/import mismatch into capability fallback", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
    // Deliberately lie at the trusted constructor boundary to force LinkError.
    recordComparisonMemoryShape(processMemory, 8, false, 2);
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessMemory: () => processMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    expect(imports.env.host_proc_compare_bytes(7, 0n, 4096, 64)).toBe(-14);
  });

  it.each([4, 8] as const)("compares exact aligned, unaligned and tail ranges at kernel width %i", width => {
    const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
    recordComparisonMemoryShape(processMemory, 4, true, 2);
    const { kernel, memory } = kernelHarness({}, width, {}, { getProcessMemory: () => processMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    const compare = imports.env.host_proc_compare_bytes;
    const current = new Uint8Array(processMemory.buffer), baseline = new Uint8Array(memory.buffer);
    for (const sourceOffset of [0, 1, 2, 3, 4, 7]) {
      for (const snapshotOffset of [0, 1, 2, 3, 4, 7]) {
        for (const len of [0, 1, 2, 3, 4, 7, 8, 9, 15, 255, 256, 257, 4096]) {
          const bytes = Uint8Array.from({ length: len }, (_, i) => (i * 29 + 17) & 255);
          const pointer = 4096 + snapshotOffset;
          current.set(bytes, sourceOffset); baseline.set(bytes, pointer);
          const kernelPointer = width === 8 ? BigInt(pointer) : pointer;
          expect(compare(7, BigInt(sourceOffset), kernelPointer, len)).toBe(0);
          for (const difference of new Set(len ? [0, Math.floor(len / 2), len - 1] : [])) {
            current[sourceOffset + difference] ^= 255;
            expect(compare(7, BigInt(sourceOffset), kernelPointer, len)).toBe(1);
            expect(baseline.slice(pointer, pointer + len)).toEqual(bytes);
            current[sourceOffset + difference] ^= 255;
          }
        }
      }
    }
  });

  it("validates the entire Rust range before resolving process memory", () => {
    const getProcessMemory = vi.fn(() => new WebAssembly.Memory({ initial: 1 }));
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    for (const [pointer, len] of [[0, 1], [131071, 2], [4096, -1], [4096, 1.5]])
      expect(imports.env.host_proc_compare_bytes(7, 0n, pointer, len)).toBe(-14);
    expect(getProcessMemory).not.toHaveBeenCalled();
  });

  it("refuses invalid full process ranges before returning an early difference", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
    recordComparisonMemoryShape(processMemory, 4, false, 2);
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessMemory: () => processMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    new Uint8Array(memory.buffer)[4096] = 91;
    for (const [address, len] of [[65535n, 2], [0x100000000n, 1], [-1n, 1], [0xffffffffffffffffn, 2]] as const)
      expect(imports.env.host_proc_compare_bytes(7, address, 4096, len)).toBe(-14);
    expect(new Uint8Array(memory.buffer)[4096]).toBe(91);
  });

  it("revalidates the native borrow after a provider grows unshared kernel memory", () => {
    const memory = new WebAssembly.Memory({ initial: 2, maximum: 3 });
    recordComparisonMemoryShape(memory, 4, false, 3);
    const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
    recordComparisonMemoryShape(processMemory, 4, false, 2);
    const bytes = Uint8Array.from([1, 2, 3, 4]);
    new Uint8Array(memory.buffer, 4096, 4).set(bytes);
    new Uint8Array(processMemory.buffer, 0, 4).set(bytes);
    const { kernel } = fullKernelHarness({}, { getProcessMemory: () => { memory.grow(1); return processMemory; } }, 4, memory);
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    expect(imports.env.host_proc_compare_bytes(7, 0n, 4096, 4)).toBe(0);
    expect(new Uint8Array(memory.buffer, 4096, 4)).toEqual(bytes);
    expect(new Uint8Array(processMemory.buffer, 0, 4)).toEqual(bytes);
  });

  it("returns EFAULT for absent or throwing process-memory providers", () => {
    for (const callbacks of [{}, { getProcessMemory: () => null }, {
      getProcessMemory: () => { throw new Error("retired process"); },
    }]) {
      const { kernel, memory } = kernelHarness({}, 4, {}, callbacks);
      const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
      new Uint8Array(memory.buffer, 4096, 4).fill(91);
      expect(imports.env.host_proc_compare_bytes(7, 0n, 4096, 4)).toBe(-14);
      expect(new Uint8Array(memory.buffer, 4096, 4)).toEqual(Uint8Array.of(91, 91, 91, 91));
    }
  });

  it("uses the current process buffer when the provider grows it", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
    recordComparisonMemoryShape(processMemory, 4, false, 2);
    const { kernel, memory } = kernelHarness({}, 4, {}, {
      getProcessMemory: () => { processMemory.grow(1); return processMemory; },
    });
    const bytes = Uint8Array.of(2, 3, 5, 7);
    new Uint8Array(processMemory.buffer, 65532, 4).set(bytes);
    new Uint8Array(memory.buffer, 4096, 4).set(bytes);
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    expect(imports.env.host_proc_compare_bytes(7, 65532n, 4096, 4)).toBe(0);
    expect(new Uint8Array(memory.buffer, 4096, 4)).toEqual(bytes);
    expect(new Uint8Array(processMemory.buffer, 65532, 4)).toEqual(bytes);
  });

  it("ignores forged buffer properties and replaced view constructors", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
    recordComparisonMemoryShape(processMemory, 4, false, 2);
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessMemory: () => processMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    const current = new Uint8Array(processMemory.buffer, 0, 257), baseline = new Uint8Array(memory.buffer, 4096, 257);
    current.fill(91); baseline.fill(91);
    Object.defineProperty(memory, "buffer", { configurable: true, get: () => { throw new Error("forged kernel buffer"); } });
    Object.defineProperty(processMemory, "buffer", { configurable: true, get: () => { throw new Error("forged process buffer"); } });
    const originalModule = WebAssembly.Module, originalInstance = WebAssembly.Instance;
    WebAssembly.Module = function () { throw new Error("replaced module constructor"); } as any;
    WebAssembly.Instance = function () { throw new Error("replaced instance constructor"); } as any;
    vi.stubGlobal("Uint8Array", function () { throw new Error("replaced byte constructor"); });
    vi.stubGlobal("Uint32Array", function () { throw new Error("replaced word constructor"); });
    try {
      expect(imports.env.host_proc_compare_bytes(7, 0n, 4096, 257)).toBe(0);
      current[256] = 73;
      expect(imports.env.host_proc_compare_bytes(7, 0n, 4096, 257)).toBe(1);
    } finally {
      vi.unstubAllGlobals();
      WebAssembly.Module = originalModule; WebAssembly.Instance = originalInstance;
      delete (memory as any).buffer; delete (processMemory as any).buffer;
    }
    expect(baseline[256]).toBe(91); expect(current[256]).toBe(73);
  });
});

describe("WasmPosixKernel public API scratch ownership", () => {
  it("converts public export pointers losslessly for each Wasm width", () => {
    const { kernel } = kernelHarness({});

    expect(kernel.toKernelPtr(0xffff_ffff)).toBe(0xffff_ffff);
    expect(() => kernel.toKernelPtr(0x1_0000_0000))
      .toThrow(/wasm32/i);
    expect(() => kernel.toKernelPtr(-1)).toThrow(/non-negative/i);
    expect(() => kernel.toKernelPtr(1.5)).toThrow(/integer/i);

    const { kernel: kernel64 } = kernelHarness({}, 8);
    expect(kernel64.toKernelPtr(0x1_0000_0000)).toBe(0x1_0000_0000n);
    expect(() =>
      kernel64.toKernelPtr(BigInt(Number.MAX_SAFE_INTEGER) + 1n)
    ).toThrow(/representable/i);
  });

  it("sends from an allocator-owned region without touching low kernel memory", () => {
    const scratchPointer = 4096;
    const allocate = vi.fn(() => scratchPointer);
    let memory!: WebAssembly.Memory;
    const send = vi.fn((
      _fd: number,
      pointer: number,
      length: number,
      _flags: number,
    ) => {
      expect(pointer).toBe(scratchPointer);
      expect(
        new Uint8Array(memory.buffer, pointer, length),
      ).toEqual(new Uint8Array([1, 2, 3, 4]));
      return length;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: allocate,
      kernel_send: send,
    });
    memory = harness.memory;
    new Uint8Array(memory.buffer).fill(0xa5, 0, 64);

    expect(harness.kernel.send(7, new Uint8Array([1, 2, 3, 4]))).toBe(4);

    expect(allocate).toHaveBeenCalledTimes(1);
    expect(new Uint8Array(memory.buffer, 0, 64))
      .toEqual(new Uint8Array(64).fill(0xa5));
  });

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s stages scalar socket options in an allocator-owned exact range",
    (_name, pointerWidth) => {
      const scratchPointer = 4096;
      const exportedPointer = pointerWidth === 8
        ? BigInt(scratchPointer)
        : scratchPointer;
      const allocate = vi.fn(() => exportedPointer);
      let memory!: WebAssembly.Memory;
      const setsockopt = vi.fn((
        fd: number,
        level: number,
        optname: number,
        pointer: number | bigint,
        length: number,
      ) => {
        expect([fd, level, optname]).toEqual([7, 1, 2]);
        expect(pointer).toBe(exportedPointer);
        expect(length).toBe(4);
        expect(
          new DataView(
            memory.buffer,
            Number(pointer),
            length,
          ).getUint32(0, true),
        ).toBe(0x89ab_cdef);
        return 0;
      });
      const harness = kernelHarness({
        kernel_alloc_scratch: allocate,
        kernel_setsockopt: setsockopt,
      }, pointerWidth);
      memory = harness.memory;
      new Uint8Array(memory.buffer).fill(0xa5, 0, 64);
      new Uint8Array(memory.buffer).fill(
        0x5a,
        scratchPointer + 4,
        scratchPointer + 20,
      );

      harness.kernel.setsockopt(7, 1, 2, 0x89ab_cdef);

      expect(allocate).toHaveBeenCalledTimes(1);
      expect(setsockopt).toHaveBeenCalledTimes(1);
      expect(new Uint8Array(memory.buffer, 0, 64))
        .toEqual(new Uint8Array(64).fill(0xa5));
      expect(new Uint8Array(memory.buffer, scratchPointer + 4, 16))
        .toEqual(new Uint8Array(16).fill(0x5a));
    },
  );

  it("never lends stale scratch bytes when public inputs spoof their length", () => {
    const scratchPointer = 4096;
    const source = hostileBytes(1, 4);
    Uint8Array.prototype.set.call(source, [0x5a]);
    let memory!: WebAssembly.Memory;
    const inspectExactInput = vi.fn((
      _first: number,
      _second: number,
      pointer: number,
      length: number,
    ) => {
      expect(pointer).toBe(scratchPointer);
      expect(length).toBe(1);
      expect(new Uint8Array(memory.buffer, pointer, length))
        .toEqual(new Uint8Array([0x5a]));
      return 1;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: () => scratchPointer,
      kernel_send: (
        fd: number,
        pointer: number,
        length: number,
        flags: number,
      ) => inspectExactInput(fd, flags, pointer, length),
      kernel_tcsetattr: inspectExactInput,
    });
    memory = harness.memory;
    new Uint8Array(memory.buffer).fill(
      0xa5,
      scratchPointer,
      scratchPointer + 8,
    );

    expect(harness.kernel.send(7, source)).toBe(1);
    harness.kernel.tcsetattr(7, 0, source);

    expect(inspectExactInput).toHaveBeenCalledTimes(2);
    expect(new Uint8Array(memory.buffer, scratchPointer, 4))
      .toEqual(new Uint8Array([0x5a, 0xa5, 0xa5, 0xa5]));
  });

  it("rejects an allocator range outside current kernel memory", () => {
    const send = vi.fn();
    const { kernel } = kernelHarness({
      kernel_alloc_scratch: () => 131_056,
      kernel_send: send,
    });

    expect(() => kernel.send(7, new Uint8Array(32)))
      .toThrow(/outside|scratch|range/i);
    expect(send).not.toHaveBeenCalled();
  });

  it("accepts exact public API capacity and rejects capacity plus one", () => {
    const scratchPointer = 4096;
    let memory!: WebAssembly.Memory;
    const send = vi.fn((
      _fd: number,
      pointer: number,
      length: number,
    ) => {
      expect(pointer).toBe(scratchPointer);
      expect(length).toBe(65_536);
      const bytes = new Uint8Array(memory.buffer);
      expect(bytes[pointer]).toBe(0x4d);
      expect(bytes[pointer + length - 1]).toBe(0x4d);
      return length;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: () => scratchPointer,
      kernel_send: send,
    });
    memory = harness.memory;
    const kernelBytes = new Uint8Array(memory.buffer);
    kernelBytes.fill(0xa5, scratchPointer + 65_536, scratchPointer + 65_552);

    expect(harness.kernel.send(7, new Uint8Array(65_536).fill(0x4d)))
      .toBe(65_536);
    expect(() => harness.kernel.send(7, new Uint8Array(65_537)))
      .toThrow(/capacity|owned range|scratch/i);
    expect(send).toHaveBeenCalledOnce();
    expect(kernelBytes.subarray(scratchPointer + 65_536, scratchPointer + 65_552))
      .toEqual(new Uint8Array(16).fill(0xa5));
  });

  it("derives poll admission from exact owned capacity, not IOV_MAX", () => {
    const scratchPointer = 4096;
    const scratchCapacity = 65_536;
    const exactCount = scratchCapacity / STRUCT_SIZE_WASM_POLL_FD;
    let memory!: WebAssembly.Memory;
    const poll = vi.fn((
      pointer: number,
      capacity: number,
      count: number,
      timeout: number,
    ) => {
      expect(pointer).toBe(scratchPointer);
      expect(capacity).toBe(scratchCapacity);
      expect(count).toBe(exactCount);
      expect(count).toBeGreaterThan(1024);
      expect(timeout).toBe(17);
      const view = new DataView(
        memory.buffer,
        pointer,
        count * STRUCT_SIZE_WASM_POLL_FD,
      );
      expect(view.getInt32(0, true)).toBe(0);
      expect(
        view.getInt32(
          (count - 1) * STRUCT_SIZE_WASM_POLL_FD,
          true,
        ),
      ).toBe(count - 1);
      view.setInt16(6, 1, true);
      view.setInt16(
        (count - 1) * STRUCT_SIZE_WASM_POLL_FD + 6,
        4,
        true,
      );
      return 2;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: () => scratchPointer,
      kernel_poll: poll,
    });
    memory = harness.memory;
    const exact = Array.from(
      { length: exactCount },
      (_, fd) => ({ fd, events: 1 }),
    );

    const ready = harness.kernel.poll(exact, 17);
    expect(ready).toHaveLength(exactCount);
    expect(ready[0]?.revents).toBe(1);
    expect(ready.at(-1)?.revents).toBe(4);
    expect(() =>
      harness.kernel.poll(
        Array.from(
          { length: exactCount + 1 },
          (_, fd) => ({ fd, events: 1 }),
        ),
        17,
      )
    ).toThrow(/owned scratch capacity 8192/i);
    expect(poll).toHaveBeenCalledOnce();
  });

  it("rejects an impossible poll producer count", () => {
    const poll = vi.fn(() => 2);
    const { kernel } = kernelHarness({
      kernel_alloc_scratch: () => 4096,
      kernel_poll: poll,
    });

    expect(() =>
      kernel.poll([{ fd: 7, events: 1 }], 0)
    ).toThrow(/invalid ready count 2/i);
  });

  it("uses the generated fd_set contract for public select", () => {
    const scratchPointer = 4096;
    let memory!: WebAssembly.Memory;
    const select = vi.fn((
      count: number,
      readPointer: number,
      readCapacity: number,
      writePointer: number,
      writeCapacity: number,
      exceptPointer: number,
      exceptCapacity: number,
      timeout: number,
    ) => {
      expect(count).toBe(SELECT_FD_SETSIZE);
      expect(timeout).toBe(0);
      expect(readPointer).toBe(scratchPointer);
      expect(readCapacity).toBe(SELECT_FD_SET_BYTES);
      expect(writePointer).toBe(scratchPointer + SELECT_FD_SET_BYTES);
      expect(writeCapacity).toBe(SELECT_FD_SET_BYTES);
      expect(exceptPointer).toBe(
        scratchPointer + 2 * SELECT_FD_SET_BYTES,
      );
      expect(exceptCapacity).toBe(SELECT_FD_SET_BYTES);
      new Uint8Array(memory.buffer).fill(
        0,
        readPointer,
        exceptPointer + SELECT_FD_SET_BYTES,
      );
      return 0;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: () => scratchPointer,
      kernel_select: select,
    });
    memory = harness.memory;

    expect(harness.kernel.select(
      SELECT_FD_SETSIZE,
      [SELECT_FD_SETSIZE - 1],
      [0],
      [1],
    )).toEqual({
      readReady: [],
      writeReady: [],
      exceptReady: [],
    });
    expect(() =>
      harness.kernel.select(SELECT_FD_SETSIZE + 1, [], [], [])
    ).toThrow(new RegExp(String(SELECT_FD_SETSIZE)));
    expect(select).toHaveBeenCalledOnce();
  });

  it.each(Array.from({ length: 8 }, (_, mask) => mask))(
    "passes wasm64 public select presence mask %i without pointer coercion",
    (mask) => {
      const scratchPointer = 4096;
      const select = vi.fn((
        count: number,
        readPointer: bigint,
        readCapacity: number,
        writePointer: bigint,
        writeCapacity: number,
        exceptPointer: bigint,
        exceptCapacity: number,
        timeout: number,
      ) => {
        expect(count).toBe(0);
        expect(timeout).toBe(0);
        expect([
          readCapacity,
          writeCapacity,
          exceptCapacity,
        ]).toEqual([
          (mask & 1) !== 0 ? SELECT_FD_SET_BYTES : 0,
          (mask & 2) !== 0 ? SELECT_FD_SET_BYTES : 0,
          (mask & 4) !== 0 ? SELECT_FD_SET_BYTES : 0,
        ]);
        expect([readPointer, writePointer, exceptPointer]).toEqual([
          (mask & 1) !== 0 ? BigInt(scratchPointer) : 0n,
          (mask & 2) !== 0
            ? BigInt(scratchPointer + SELECT_FD_SET_BYTES)
            : 0n,
          (mask & 4) !== 0
            ? BigInt(scratchPointer + 2 * SELECT_FD_SET_BYTES)
            : 0n,
        ]);
        return 0;
      });
      const { kernel } = kernelHarness({
        kernel_alloc_scratch: () => BigInt(scratchPointer),
        kernel_select: select,
      }, 8);

      expect(kernel.select(
        0,
        (mask & 1) !== 0 ? [] : null,
        (mask & 2) !== 0 ? [] : null,
        (mask & 4) !== 0 ? [] : null,
      )).toEqual({
        readReady: [],
        writeReady: [],
        exceptReady: [],
      });
      expect(select).toHaveBeenCalledOnce();
    },
  );

  it("converts public wasm64 scalar and no-argument ioctl values", () => {
    const scratchPointer = 4096;
    const scalarRequest = 0x540b;
    const noArgumentRequest = 0x41;
    expect(IOCTL_REQUESTS[scalarRequest]?.argKind).toBe("scalar-i32");
    expect(IOCTL_REQUESTS[noArgumentRequest]?.argKind).toBe("none");
    const ioctl = vi.fn(() => 0);
    const { kernel } = kernelHarness({
      kernel_alloc_scratch: () => BigInt(scratchPointer),
      kernel_ioctl: ioctl,
    }, 8);

    expect(kernel.ioctl(7, scalarRequest, -1)).toEqual(new Uint8Array(0));
    expect(kernel.ioctl(8, noArgumentRequest)).toEqual(new Uint8Array(0));

    expect(ioctl).toHaveBeenNthCalledWith(
      1,
      7,
      scalarRequest,
      0xffff_ffffn,
      0,
      4,
    );
    expect(ioctl).toHaveBeenNthCalledWith(
      2,
      8,
      noArgumentRequest,
      0n,
      0,
      4,
    );
  });

  it("does not drain audio through an allocator range it does not own", () => {
    const drain = vi.fn(() => 1);
    const { kernel } = kernelHarness({
      kernel_alloc_scratch: () => 131_056,
      kernel_drain_audio: drain,
    });

    expect(kernel.drainAudio(new Uint8Array(32))).toBe(0);
    expect(drain).not.toHaveBeenCalled();
  });

  it("bounds exact and capacity-plus-one audio drains to the audio region", () => {
    const scratchPointer = 4096;
    let memory!: WebAssembly.Memory;
    const drain = vi.fn((pointer: number, length: number) => {
      expect(pointer).toBe(scratchPointer);
      expect(length).toBe(65_536);
      new Uint8Array(memory.buffer, pointer, length).fill(0x6d);
      return length;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: () => scratchPointer,
      kernel_drain_audio: drain,
    });
    memory = harness.memory;
    const kernelBytes = new Uint8Array(memory.buffer);
    kernelBytes.fill(0xa5, scratchPointer + 65_536, scratchPointer + 65_552);

    const exact = new Uint8Array(65_536);
    expect(harness.kernel.drainAudio(exact)).toBe(65_536);
    expect(exact.every((byte) => byte === 0x6d)).toBe(true);

    const plusOne = new Uint8Array(65_537).fill(0xa5);
    expect(harness.kernel.drainAudio(plusOne)).toBe(65_536);
    expect(plusOne.subarray(0, 65_536).every((byte) => byte === 0x6d))
      .toBe(true);
    expect(plusOne[65_536]).toBe(0xa5);
    expect(drain).toHaveBeenCalledTimes(2);
    expect(kernelBytes.subarray(scratchPointer + 65_536, scratchPointer + 65_552))
      .toEqual(new Uint8Array(16).fill(0xa5));
  });

  it("stages truncate paths through allocator-owned scratch", () => {
    const scratchPointer = 4096;
    const allocate = vi.fn(() => scratchPointer);
    let memory!: WebAssembly.Memory;
    const truncate = vi.fn((
      pointer: number,
      length: number,
      truncateLength: bigint,
    ) => {
      expect(pointer).toBe(scratchPointer);
      expect(new TextDecoder().decode(
        new Uint8Array(memory.buffer, pointer, length),
      )).toBe("/tmp/example");
      expect(truncateLength).toBe(7n);
      return 0;
    });
    const harness = kernelHarness({
      kernel_alloc_scratch: allocate,
      kernel_truncate: truncate,
    });
    memory = harness.memory;

    harness.kernel.truncate("/tmp/example", 7);

    expect(allocate).toHaveBeenCalledTimes(1);
    expect(truncate).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s passes the public ftruncate length through the direct i64 ABI",
    (_name, pointerWidth) => {
      const length = 0x1_0000_0001;
      const ftruncate = vi.fn((fd: number, wasmLength: bigint) => {
        if (typeof wasmLength !== "bigint") {
          throw new TypeError("Wasm i64 arguments require BigInt");
        }
        expect(fd).toBe(7);
        expect(wasmLength).toBe(BigInt(length));
        return 0;
      });
      const { kernel } = kernelHarness(
        { kernel_ftruncate: ftruncate },
        pointerWidth,
      );

      kernel.ftruncate(7, length);

      expect(ftruncate).toHaveBeenCalledWith(7, BigInt(length));
    },
  );

  it.each([
    ["wasm32 negative", 4, -1],
    ["wasm32 fractional", 4, 1.5],
    ["wasm32 unsafe", 4, Number.MAX_SAFE_INTEGER + 1],
    ["wasm64 negative", 8, -1],
    ["wasm64 fractional", 8, 1.5],
    ["wasm64 unsafe", 8, Number.MAX_SAFE_INTEGER + 1],
  ] as const)(
    "rejects a %s public ftruncate length before entering Wasm",
    (_name, pointerWidth, length) => {
      const ftruncate = vi.fn(() => 0);
      const { kernel } = kernelHarness(
        { kernel_ftruncate: ftruncate },
        pointerWidth,
      );

      expect(() => kernel.ftruncate(7, length)).toThrow(
        /non-negative safe integer/,
      );
      expect(ftruncate).not.toHaveBeenCalled();
    },
  );
});

describe("Rust-owned host import ranges", () => {
  it("reports stable readonly nosuid storage for an anonymous program image", () => {
    const delegated = vi.fn();
    const { kernel, memory } = fullKernelHarness({ fstatfs: delegated });
    const handle = kernel.registerProgramImage(Uint8Array.of(0, 97, 115, 109));
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    expect(imports.env.host_fstatfs(handle, 4096)).toBe(0);
    const view = new DataView(memory.buffer, 4096);
    expect(view.getUint32(0, true)).toBe(0x4b505247);
    expect(view.getBigUint64(8, true)).toBe(1n);
    expect(view.getBigUint64(32, true)).toBe(1n);
    expect(view.getUint32(64, true)).toBe(3);
    expect(imports.env.host_fstatfs(handle, memory.buffer.byteLength - 1)).toBe(-14);
    expect(delegated).not.toHaveBeenCalled();
    expect(imports.env.host_close(handle)).toBe(0);
    expect(kernel.heldProgramImageCount).toBe(0);
  });

  it("rejects a truncated kernel source instead of invoking the backend", () => {
    // `host_openat` takes a directory handle plus ONE path component; the
    // component's bytes are the kernel-owned source that must be range-checked
    // before the backend is reached.
    const openat = vi.fn(() => 7);
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { openat } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const pointer = memory.buffer.byteLength - 2;

    expect(imports.env.host_openat(0n, pointer, 4, 0, 0)).toBe(-14n);
    expect(openat).not.toHaveBeenCalled();
  });

  it("accepts an exact-end source and rejects capacity plus one", () => {
    const write = vi.fn(() => 4);
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { write } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const pointer = memory.buffer.byteLength - 4;
    new Uint8Array(memory.buffer, pointer, 4).set([1, 2, 3, 4]);

    expect(imports.env.host_write(9n, pointer, 4)).toBe(4);
    expect(write).toHaveBeenCalledWith(
      9,
      new Uint8Array([1, 2, 3, 4]),
      null,
      4,
    );
    write.mockClear();
    expect(imports.env.host_write(9n, pointer, 5)).toBe(-14);
    expect(write).not.toHaveBeenCalled();
  });

  it.each([
    ["null pointer", 0, 1],
    ["negative length", 4096, -1],
    ["fractional length", 4096, 1.5],
    ["unsafe length", 4096, Number.MAX_SAFE_INTEGER + 1],
  ])("rejects a %s before a kernel-source callback", (_name, pointer, length) => {
    const write = vi.fn(() => 0);
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { write } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_write(9n, pointer, length)).toBe(-14);
    expect(write).not.toHaveBeenCalled();
  });

  it("rejects an unrepresentable wasm64 network source without aliasing", () => {
    const send = vi.fn(() => 1);
    const { kernel, memory } = kernelHarness({}, 8);
    Object.assign(kernel, {
      io: { network: { send } },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_net_send(
      1,
      BigInt(Number.MAX_SAFE_INTEGER) + 1n,
      1,
      0,
    )).toBe(-14);
    expect(send).not.toHaveBeenCalled();
  });

  it("rejects a lossy file-length conversion before PlatformIO", () => {
    const ftruncate = vi.fn();
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { ftruncate } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_ftruncate(
      9n,
      BigInt(Number.MAX_SAFE_INTEGER) + 1n,
    )).toBe(-75);
    expect(ftruncate).not.toHaveBeenCalled();
  });

  it("publishes a staged read without lending kernel memory to PlatformIO", () => {
    let retained: Uint8Array | undefined;
    const read = vi.fn((
      _handle: number,
      destination: Uint8Array,
    ) => {
      retained = destination;
      destination.set([0x41, 0x42]);
      return 2;
    });
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { read } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_read(8n, 4096, 4)).toBe(2);
    expect(new Uint8Array(memory.buffer, 4096, 4))
      .toEqual(new Uint8Array([0x41, 0x42, 0, 0]));
    retained![0] = 0x7f;
    expect(new Uint8Array(memory.buffer, 4096, 2))
      .toEqual(new Uint8Array([0x41, 0x42]));
  });

  it.each([4, 8] as const)(
    "publishes a positioned wasm%d read at the exact memory boundary",
    (pointerWidth) => {
      const exactOffset = (1n << 53n) + 1n;
      let retained: Uint8Array | undefined;
      const read = vi.fn((
        _handle: number,
        destination: Uint8Array,
        offset: number | bigint | null,
      ) => {
        retained = destination;
        expect(offset).toBe(exactOffset);
        destination.set([0x31, 0x32, 0x33, 0x34]);
        return 4;
      });
      const { kernel, memory } = kernelHarness({}, pointerWidth);
      Object.assign(kernel, { io: { read } });
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };
      const destination = memory.buffer.byteLength - 4;
      const pointer = pointerWidth === 4
        ? destination
        : BigInt(destination);

      expect(imports.env.host_pread(
        8n,
        pointer,
        4,
        1,
        0x20_0000,
      )).toBe(4);
      expect(read).toHaveBeenCalledWith(
        8,
        expect.any(Uint8Array),
        exactOffset,
        4,
      );
      expect(new Uint8Array(memory.buffer, destination, 4))
        .toEqual(new Uint8Array([0x31, 0x32, 0x33, 0x34]));

      retained![0] = 0x7f;
      expect(new Uint8Array(memory.buffer, destination, 4))
        .toEqual(new Uint8Array([0x31, 0x32, 0x33, 0x34]));

      read.mockClear();
      expect(imports.env.host_pread(
        8n,
        pointer,
        5,
        1,
        0x20_0000,
      )).toBe(-14);
      expect(read).not.toHaveBeenCalled();
    },
  );

  it("rejects an oversized positioned-read result without publishing bytes", () => {
    const read = vi.fn((
      _handle: number,
      destination: Uint8Array,
    ) => {
      destination.fill(0x6b);
      return destination.byteLength + 1;
    });
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { read } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer, 4096, 8).fill(0xa5);

    expect(imports.env.host_pread(8n, 4096, 4, 0, 0)).toBe(-5);
    expect(new Uint8Array(memory.buffer, 4096, 8))
      .toEqual(new Uint8Array(8).fill(0xa5));
  });

  it.each([4, 8] as const)(
    "passes an exact positioned wasm%d write without stream callbacks",
    (pointerWidth) => {
      const exactOffset = (1n << 53n) + 1n;
      const write = vi.fn(() => 4);
      const onStdout = vi.fn();
      const { kernel, memory } = kernelHarness({}, pointerWidth);
      Object.assign(kernel, {
        io: { write },
        callbacks: { onStdout },
      });
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };
      const source = memory.buffer.byteLength - 4;
      new Uint8Array(memory.buffer, source, 4).set([1, 2, 3, 4]);
      const pointer = pointerWidth === 4 ? source : BigInt(source);

      expect(imports.env.host_pwrite(
        1n,
        pointer,
        4,
        1,
        0x20_0000,
      )).toBe(4);
      expect(write).toHaveBeenCalledWith(
        1,
        new Uint8Array([1, 2, 3, 4]),
        exactOffset,
        4,
      );
      expect(onStdout).not.toHaveBeenCalled();

      write.mockClear();
      expect(imports.env.host_pwrite(
        1n,
        pointer,
        5,
        1,
        0x20_0000,
      )).toBe(-14);
      expect(write).not.toHaveBeenCalled();
    },
  );

  it.each([4, 8] as const)(
    "passes a bounded wasm%d append through the explicit backend operation",
    (pointerWidth) => {
      const append = vi.fn(() => ({ written: 4, end: 19 }));
      const write = vi.fn();
      const onStdout = vi.fn();
      const { kernel, memory } = kernelHarness(
        {},
        pointerWidth,
        { append, write },
        { onStdout },
      );
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };
      const source = memory.buffer.byteLength - 4;
      new Uint8Array(memory.buffer, source, 4).set([4, 3, 2, 1]);
      const pointer = pointerWidth === 4 ? source : BigInt(source);

      expect(imports.env.host_append(1n, pointer, 4, -1, -1)).toBe(4);
      expect(append).toHaveBeenCalledWith(
        1,
        new Uint8Array([4, 3, 2, 1]),
        4,
        null,
      );
      expect(imports.env.host_append_position(1n, 4)).toBe(19n);
      expect(write).not.toHaveBeenCalled();
      expect(onStdout).not.toHaveBeenCalled();

      append.mockClear();
      expect(imports.env.host_append(1n, pointer, 5, -1, -1)).toBe(-14);
      expect(append).not.toHaveBeenCalled();
    },
  );

  it("throws on an impossible append count returned by a backend", () => {
    const append = vi.fn(() => ({ written: 2, end: 2 }));
    const { kernel, memory } = kernelHarness({}, 4, { append });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer, 4096, 1)[0] = 0x41;

    expect(() => imports.env.host_append(8n, 4096, 1, -1, -1))
      .toThrow(/invalid append byte count/i);
  });

  it("reconstructs signed i64 seek words without Number precision loss", () => {
    const seek = vi.fn((
      _handle: number,
      offset: number | bigint,
    ) => offset < 0 ? 17 : offset);
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { seek } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_seek(8n, 1, 0x20_0000, 0))
      .toBe((1n << 53n) + 1n);
    expect(imports.env.host_seek(8n, 0xffff_ffff, -1, 0)).toBe(17n);
    expect(seek.mock.calls.map((call) => call[1]))
      .toEqual([(1n << 53n) + 1n, -1n]);
  });

  it.each([-1n, -(1n << 63n)])(
    "maps malformed negative backend seek result %s to EIO",
    (backendResult) => {
      const { kernel, memory } = kernelHarness({});
      Object.assign(kernel, {
        io: { seek: vi.fn(() => backendResult) },
      });
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };

      expect(imports.env.host_seek(8n, 0, 0, 0)).toBe(-5n);
    },
  );

  it("rejects an invalid read destination before consuming backend data", () => {
    const read = vi.fn(() => 1);
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, { io: { read } });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_read(
      8n,
      memory.buffer.byteLength - 2,
      4,
    )).toBe(-14);
    expect(read).not.toHaveBeenCalled();
  });

  it("rejects network output larger than the Rust-provided capacity", () => {
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      io: {
        network: {
          recv: () => new Uint8Array(8).fill(0x6b),
        },
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer).fill(0xa5, 4096, 4112);

    expect(imports.env.host_net_recv(1, 4096, 4, 0)).toBe(-5);
    expect(new Uint8Array(memory.buffer, 4096, 16))
      .toEqual(new Uint8Array(16).fill(0xa5));
  });

  it("uses a producer's intrinsic byte span instead of overridable length properties", () => {
    const output = hostileBytes(20);
    output.fill(0x6b);
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      io: {
        network: {
          recv: () => output,
        },
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer).fill(0xa5, 4096, 4120);

    expect(imports.env.host_net_recv(1, 4096, 4, 0)).toBe(-5);
    expect(new Uint8Array(memory.buffer, 4096, 24))
      .toEqual(new Uint8Array(24).fill(0xa5));
    expect(() => kernel.testAuthority.writeKernelBytes(4096, 4, output))
      .toThrow(/20 exceeds capacity 4/i);
    expect(new Uint8Array(memory.buffer, 4096, 24))
      .toEqual(new Uint8Array(24).fill(0xa5));
  });

  it("rejects a non-typed-array address producer without touching kernel memory", () => {
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      io: {
        network: {
          getaddrinfo: () => ({
            byteLength: 1,
            length: 20,
            0: 127,
          }),
        },
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer, 2048, 2).set([0x78, 0]);
    new Uint8Array(memory.buffer).fill(0xa5, 4096, 4112);

    expect(imports.env.host_getaddrinfo(2048, 1, 4096, 4)).toBe(-5);
    expect(new Uint8Array(memory.buffer, 4096, 16))
      .toEqual(new Uint8Array(16).fill(0xa5));
  });

  it("preserves an asynchronous DNS EAGAIN before producer validation", () => {
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      io: {
        network: {
          getaddrinfo: () => {
            throw Object.assign(new Error("DNS pending"), { errno: 11 });
          },
        },
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer, 2048, 2).set([0x78, 0]);
    new Uint8Array(memory.buffer).fill(0xa5, 4096, 4112);

    expect(imports.env.host_getaddrinfo(2048, 1, 4096, 4)).toBe(-11);
    expect(new Uint8Array(memory.buffer, 4096, 16))
      .toEqual(new Uint8Array(16).fill(0xa5));
  });

  it("answers host stdin handle 0 with EOF and preserves the canary", () => {
    // Host-supplied stdin is a kernel pipe installed at spawn; host handle 0
    // is only what a process sees when the host supplied none.
    const { kernel, memory } = kernelHarness({});
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer).fill(0xa5, 4096, 4104);

    expect(imports.env.host_read(0n, 4096, 4)).toBe(0);
    expect(new Uint8Array(memory.buffer, 4096, 8))
      .toEqual(new Uint8Array(8).fill(0xa5));
  });

  it("rejects a null positive-length getrandom pointer", () => {
    const { kernel, memory } = kernelHarness({});
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_getrandom(0, 1)).toBe(-14);
  });

  function withEntropyProvider(provider: unknown, operation: () => void): void {
    const previous = Object.getOwnPropertyDescriptor(globalThis, "crypto");
    Object.defineProperty(globalThis, "crypto", { configurable: true, value: provider });
    try { operation(); }
    finally {
      if (previous) Object.defineProperty(globalThis, "crypto", previous);
      else Reflect.deleteProperty(globalThis, "crypto");
    }
  }

  for (const width of [4, 8] as const) {
    const pointer = width === 8 ? 4096n : 4096;
    it.each([undefined, null, {}])(`refuses missing entropy without weak bytes (wasm${width})`, (provider) => {
      const { kernel, memory } = kernelHarness({}, width);
      const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => any> };
      const bytes = new Uint8Array(memory.buffer);
      bytes.fill(0xa5, 4095, 4101);
      const weakRandom = vi.spyOn(Math, "random").mockImplementation(() => { throw new Error("Weak entropy used"); });
      try {
        withEntropyProvider(provider, () => {
          expect(imports.env.host_getrandom(pointer, 4)).toBe(-38);
          expect(imports.env.host_getrandom(pointer, 0)).toBe(0);
        });
        expect(weakRandom).not.toHaveBeenCalled();
        expect(Array.from(bytes.subarray(4095, 4101))).toEqual(Array(6).fill(0xa5));
      } finally { weakRandom.mockRestore(); }
    });

    it(`preserves the destination when a provider mutates its private window then fails (wasm${width})`, () => {
      const { kernel, memory } = kernelHarness({}, width);
      const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => any> };
      const bytes = new Uint8Array(memory.buffer);
      bytes.fill(0xa5, 4095, 4101);
      const provider = {
        getRandomValues(view: Uint8Array) {
          view.fill(0x42);
          throw Object.assign(new Error("Entropy source failed"), { errno: 5 });
        },
      };
      withEntropyProvider(provider, () => expect(imports.env.host_getrandom(pointer, 4)).toBe(-5));
      expect(Array.from(bytes.subarray(4095, 4101))).toEqual(Array(6).fill(0xa5));
    });
  }

  for (const pointerWidth of [4, 8] as const) {
    it(`bounds random backing allocations and returns a prefix (wasm${pointerWidth * 8})`, () => {
      const memory = new WebAssembly.Memory({ initial: 50, maximum: 50, shared: true });
      recordComparisonMemoryShape(memory, 4, true, 50);
      const { kernel } = fullKernelHarness({}, {}, pointerWidth, memory);
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };
      const getRandomValues = vi.spyOn(globalThis.crypto, "getRandomValues")
        .mockImplementation((view: any) => {
          expect(view.buffer).toBeInstanceOf(ArrayBuffer);
          expect(view.byteLength).toBeLessThanOrEqual(65_536);
          expect(view.buffer.byteLength).toBeLessThanOrEqual(65_536);
          view.fill((getRandomValues.mock.calls.length % 251) + 1);
          return view;
        });
      try {
        for (const size of [0, 1, 65_535, 65_536, 65_537, 1_048_576, 3 * 1_048_576 + 29]) {
          getRandomValues.mockClear();
          const bytes = new Uint8Array(memory.buffer, 4095, size + 2);
          bytes.fill(0xa5);
          const count = Math.min(size, 65_536);
          expect(imports.env.host_getrandom(pointerWidth === 8 ? 4096n : 4096, size)).toBe(count);
          expect(getRandomValues).toHaveBeenCalledTimes(size === 0 ? 0 : 1);
          expect(bytes[0]).toBe(0xa5);
          expect(bytes[size + 1]).toBe(0xa5);
          for (let i = 0; i < size; i++) {
            if (bytes[i + 1] !== (i < count ? 2 : 0xa5)) {
              throw new Error(`incorrect random byte at ${i} for size ${size}`);
            }
          }
        }
      } finally {
        getRandomValues.mockRestore();
      }
    });
  }

  it("preserves an earlier published window when the next entropy import fails", () => {
    const memory = new WebAssembly.Memory({ initial: 3, maximum: 3, shared: true });
    recordComparisonMemoryShape(memory, 4, true, 3);
    const { kernel } = fullKernelHarness({}, {}, 4, memory);
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const bytes = new Uint8Array(memory.buffer, 4095, 65_539);
    bytes.fill(0xa5);
    const getRandomValues = vi.spyOn(globalThis.crypto, "getRandomValues")
      .mockImplementationOnce((view: any) => { view.fill(7); return view; })
      .mockImplementationOnce(() => { throw new Error("entropy unavailable"); });
    try {
      expect(imports.env.host_getrandom(4096, 65_537)).toBe(65_536);
      expect(imports.env.host_getrandom(4096 + 65_536, 1)).toBe(-5);
      expect(getRandomValues).toHaveBeenCalledTimes(2);
      expect(bytes[0]).toBe(0xa5);
      expect(bytes.subarray(1, 65_537)).toEqual(new Uint8Array(65_536).fill(7));
      expect(bytes.subarray(65_537)).toEqual(new Uint8Array(2).fill(0xa5));
    } finally {
      getRandomValues.mockRestore();
    }
  });

  it("rejects an unrepresentable wasm64 process-copy destination before a kernel write", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1 });
    const { kernel, memory } = kernelHarness({}, 8);
    Object.assign(kernel, {
      callbacks: {
        getProcessMemory: () => processMemory,
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer).fill(0xa5, 4096, 4100);

    expect(imports.env.host_proc_read_bytes(
      7,
      1024n,
      BigInt(Number.MAX_SAFE_INTEGER) + 1n,
      4,
    )).toBe(-14);
    expect(new Uint8Array(memory.buffer, 4096, 4))
      .toEqual(new Uint8Array(4).fill(0xa5));
  });

  it("validates guest destinations without reading, allocating, or changing their bytes", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1 });
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessMemory: () => processMemory });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => number> };
    new Uint8Array(processMemory.buffer).fill(0xa5);
    expect(imports.env.host_proc_validate_range(7, 0n, 65536, 2)).toBe(0);
    for (const [address, length] of [[1n, 65536], [0xffffffffffffffffn, 1], [0n, 2147483647]] as const) {
      expect(imports.env.host_proc_validate_range(7, address, length, 2)).toBe(-14);
    }
    expect(new Uint8Array(processMemory.buffer)).toEqual(new Uint8Array(65536).fill(0xa5));
  });

  it("transfers at guest address zero but refuses a null kernel range", () => {
    // Address zero means two different things on the two sides of this copy.
    //
    // On the PROCESS side it is an ordinary addressable byte: WebAssembly
    // reserves nothing at offset 0, and `host/test/fixtures/wasi-hello.wat`
    // places its `ciovec` there on purpose, so refusing it breaks a guest that
    // is doing nothing wrong. The C null-pointer convention still holds for
    // arguments that ARE C pointers, but it is enforced by the syscall that
    // knows which those are -- `guest_ptr`'s rule 4 -- not by this byte mover.
    //
    // On the KERNEL side zero means the Rust allocator returned nothing, so it
    // stays a refusal.
    const processMemory = new WebAssembly.Memory({ initial: 1 });
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      callbacks: {
        getProcessMemory: () => processMemory,
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer, 4096, 4).set([1, 2, 3, 4]);
    new Uint8Array(processMemory.buffer, 0, 4).fill(0xa5);

    // Kernel -> process at guest address zero.
    expect(imports.env.host_proc_write_bytes(7, 0n, 4096, 4)).toBe(0);
    expect(new Uint8Array(processMemory.buffer, 0, 4))
      .toEqual(new Uint8Array([1, 2, 3, 4]));

    // Process -> kernel from guest address zero.
    new Uint8Array(processMemory.buffer, 0, 4).set([9, 8, 7, 6]);
    expect(imports.env.host_proc_read_bytes(7, 0n, 4096, 4)).toBe(0);
    expect(new Uint8Array(memory.buffer, 4096, 4))
      .toEqual(new Uint8Array([9, 8, 7, 6]));

    // A null KERNEL range is still allocator failure, in both directions.
    expect(imports.env.host_proc_write_bytes(7, 0n, 0, 4)).toBe(-14);
    expect(imports.env.host_proc_read_bytes(7, 0n, 0, 4)).toBe(-14);
    expect(new Uint8Array(processMemory.buffer, 0, 4))
      .toEqual(new Uint8Array([9, 8, 7, 6]));
  });

  it("enforces exact process-memory transfer boundaries", () => {
    const processMemory = new WebAssembly.Memory({ initial: 1 });
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      callbacks: {
        getProcessMemory: () => processMemory,
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const processEnd = processMemory.buffer.byteLength;
    new Uint8Array(memory.buffer, 4096, 4).set([1, 2, 3, 4]);

    expect(imports.env.host_proc_write_bytes(
      7,
      BigInt(processEnd - 4),
      4096,
      4,
    )).toBe(0);
    expect(new Uint8Array(processMemory.buffer, processEnd - 4, 4))
      .toEqual(new Uint8Array([1, 2, 3, 4]));
    expect(imports.env.host_proc_write_bytes(
      7,
      BigInt(processEnd - 4),
      4096,
      5,
    )).toBe(-14);

    new Uint8Array(processMemory.buffer, processEnd - 4, 4)
      .set([5, 6, 7, 8]);
    expect(imports.env.host_proc_read_bytes(
      7,
      BigInt(processEnd - 4),
      8192,
      4,
    )).toBe(0);
    expect(new Uint8Array(memory.buffer, 8192, 4))
      .toEqual(new Uint8Array([5, 6, 7, 8]));
    expect(imports.env.host_proc_read_bytes(
      7,
      BigInt(processEnd - 4),
      8192,
      5,
    )).toBe(-14);
  });

  it.each([4, 8] as const)(
    "copies a large process range into an independent wasm%s Rust destination",
    (pointerWidth) => {
      const processMemory = new WebAssembly.Memory({ initial: 1 });
      const { kernel, memory } = fullKernelHarness({}, {
        getProcessMemory: () => processMemory,
      }, pointerWidth);
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };
      const length = 48 * 1024 + 3;
      const source = new Uint8Array(processMemory.buffer, 31, length);
      for (let i = 0; i < length; i++) source[i] = (i * 37) & 255;
      const expected = source.slice();
      new Uint8Array(memory.buffer).fill(0xa5, 4095, 4097 + length);

      expect(imports.env.host_proc_read_bytes(
        7, 31n, pointerWidth === 8 ? 4096n : 4096, length,
      )).toBe(0);
      source.fill(0);
      expect(new Uint8Array(memory.buffer, 4096, length)).toEqual(expected);
      expect(new Uint8Array(memory.buffer)[4095]).toBe(0xa5);
      expect(new Uint8Array(memory.buffer)[4096 + length]).toBe(0xa5);
    },
  );

  it.each([4, 8] as const)(
    "rechecks the wasm%s Rust allocation after process lookup grows memory",
    (pointerWidth) => {
      const processMemory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
      const memory = new WebAssembly.Memory({ initial: 2, maximum: 3 });
      const { kernel } = fullKernelHarness({}, {
        getProcessMemory: () => {
          memory.grow(1);
          processMemory.grow(1);
          new Uint8Array(processMemory.buffer, 65568, 4).set([9, 8, 7, 6]);
          return processMemory;
        },
      }, pointerWidth, memory);
      const imports = kernel.testAuthority.buildImportObject(memory) as {
        env: Record<string, (...args: any[]) => any>;
      };
      new Uint8Array(memory.buffer).fill(0xa5, 4095, 4101);

      expect(imports.env.host_proc_read_bytes(
        7, 65568n, pointerWidth === 8 ? 4096n : 4096, 4,
      )).toBe(0);
      expect(new Uint8Array(memory.buffer, 4095, 6))
        .toEqual(new Uint8Array([0xa5, 9, 8, 7, 6, 0xa5]));
    },
  );

  it("rejects a guest address above 4 GiB instead of aliasing its low bits", () => {
    // The regression the `u64` widening exists to make impossible: a wasm64
    // guest address whose low 32 bits name a perfectly valid offset in the
    // process's first page. Narrowing it — which a hardcoded pointer width of
    // 4 would have done — would write to offset 128 of a different part of the
    // address space than the caller named. It must be an EFAULT instead.
    const processMemory = new WebAssembly.Memory({ initial: 1 });
    const { kernel, memory } = kernelHarness({});
    Object.assign(kernel, {
      callbacks: {
        getProcessMemory: () => processMemory,
      },
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    new Uint8Array(memory.buffer, 4096, 4).set([1, 2, 3, 4]);
    new Uint8Array(processMemory.buffer, 0, 256).fill(0xa5);

    const aliasing = (1n << 32n) | 128n;
    expect(imports.env.host_proc_write_bytes(7, aliasing, 4096, 4)).toBe(-14);
    expect(new Uint8Array(processMemory.buffer, 128, 4))
      .toEqual(new Uint8Array(4).fill(0xa5));
    expect(imports.env.host_proc_read_bytes(7, aliasing, 8192, 4)).toBe(-14);
    expect(new Uint8Array(memory.buffer, 8192, 4))
      .toEqual(new Uint8Array(4));

    // The same low bits, offered honestly as a 32-bit address, still work —
    // so the rejection above is about the address's magnitude, not a blanket
    // refusal of the widened parameter.
    expect(imports.env.host_proc_write_bytes(7, 128n, 4096, 4)).toBe(0);
    expect(new Uint8Array(processMemory.buffer, 128, 4))
      .toEqual(new Uint8Array([1, 2, 3, 4]));
  });

  it("rejects lossy device metadata conversions before registration", () => {
    const { kernel, memory } = fullKernelHarness({}, {}, 8);
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const invalid = BigInt(Number.MAX_SAFE_INTEGER) + 1n;

    expect(() =>
      imports.env.host_bind_framebuffer(7, invalid, 4096n, 1, 1, 4, 0)
    ).toThrow(/representable|safe/i);
    expect(kernel.framebuffers.get(7)).toBeUndefined();
    expect(imports.env.host_gbm_bo_create(
      7,
      1,
      invalid,
      1,
      1,
      4,
    )).toBe(-75);
    expect(() => imports.env.host_gl_bind(7, invalid, 4096n))
      .toThrow(/representable|safe/i);
    expect(kernel.gl.get(7)).toBeUndefined();
  });

  it("reports a host BO allocation failure without publishing an entry", () => {
    const { kernel, memory } = fullKernelHarness();
    const create = vi.spyOn(kernel.bos, "create").mockImplementation(() => {
      throw new RangeError("allocation failed");
    });
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_gbm_bo_create(7, 1, 4096n, 1, 1, 4))
      .toBe(-12);
    expect(create).toHaveBeenCalledTimes(1);
    expect(kernel.bos.get(7, 1)).toBeUndefined();
  });

  it("preflights GL output before executing a query", () => {
    const { kernel, memory } = fullKernelHarness();
    kernel.gl.bind({ pid: 7, cmdbufAddr: 4096, cmdbufLen: 4096 });
    const getError = vi.fn().mockReturnValue(0);
    kernel.gl.get(7)!.errors.push(0x501);
    kernel.gl.get(7)!.gl = new Proxy({ getError }, {
      get(target, name) {
        if (name === "getError") return target.getError;
        if (name === "createVertexArray") return () => ({});
        return () => {};
      },
    }) as unknown as WebGL2RenderingContext;
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };

    expect(imports.env.host_gl_query(
      7,
      QOP_GET_ERROR,
      0,
      0,
      memory.buffer.byteLength - 2,
      4,
    )).toBe(-14);
    expect(getError).not.toHaveBeenCalled();

    expect(imports.env.host_gl_query(
      7,
      QOP_GET_ERROR,
      0,
      0,
      memory.buffer.byteLength - 4,
      4,
    )).toBe(4);
    expect(getError).toHaveBeenCalledTimes(1);
    expect(
      new DataView(memory.buffer).getUint32(
        memory.buffer.byteLength - 4,
        true,
      ),
    ).toBe(0x501);
  });

  it.each([4, 8] as const)(
    "writes the generated KMS mode size at the exact wasm%d memory boundary",
    (pointerWidth) => {
    const { kernel, memory } = fullKernelHarness({}, {}, pointerWidth);
    const imports = kernel.testAuthority.buildImportObject(memory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const exactPointer =
      memory.buffer.byteLength - STRUCT_SIZE_WPK_DRM_MODE_MODEINFO;
    const pointer = (value: number): number | bigint =>
      pointerWidth === 4 ? value : BigInt(value);

    expect(() =>
      imports.env.host_kms_mode_info(1, pointer(exactPointer))
    ).not.toThrow();
    expect(
      new Uint8Array(
        memory.buffer,
        exactPointer,
        STRUCT_SIZE_WPK_DRM_MODE_MODEINFO,
      ).some((byte) => byte !== 0),
    ).toBe(true);
    expect(() =>
      imports.env.host_kms_mode_info(1, pointer(exactPointer + 1))
    ).toThrow(/outside|range/i);
    },
  );

  it("restores the unsigned high bit of a raw wasm32 import pointer", () => {
    const highMemory = new WebAssembly.Memory({
      initial: 32_769,
      maximum: 32_769,
    });
    const { kernel } = fullKernelHarness({}, {}, 4, highMemory);
    const imports = kernel.testAuthority.buildImportObject(highMemory) as {
      env: Record<string, (...args: any[]) => any>;
    };
    const unsignedPointer = 0x8000_0020;
    const signedImportPointer = unsignedPointer | 0;

    expect(signedImportPointer).toBeLessThan(0);
    expect(() =>
      imports.env.host_kms_mode_info(1, signedImportPointer)
    ).not.toThrow();
    expect(
      new Uint8Array(
        highMemory.buffer,
        unsignedPointer,
        STRUCT_SIZE_WPK_DRM_MODE_MODEINFO,
      ).some((byte) => byte !== 0),
    ).toBe(true);
  });
});

it("GL queries select the caller's state even without a command submission", () => {
  const { kernel, memory } = fullKernelHarness();
  let clearColor = [0,0,0,0];
  const gl = new Proxy({}, {
    get(_target, key) {
      if (key === "clearColor") return (...value: number[]) => { clearColor = value; };
      if (key === "getParameter") return () => clearColor;
      if (key === "getError") return () => 0;
      if (key === "createVertexArray") return () => ({});
      return () => {};
    },
  }) as WebGL2RenderingContext;
  for (const [pid, value] of [[7,[0.125,0.25,0.375,1]], [8,[0.5,0.625,0.75,1]]] as const) {
    kernel.gl.bind({ pid, cmdbufAddr: 4096, cmdbufLen: 4096 });
    const binding = kernel.gl.get(pid)!;
    binding.gl = gl;
    binding.shadow.clearColor = [...value];
  }
  const imports = kernel.testAuthority.buildImportObject(memory) as {
    env: Record<string, (...args: any[]) => any>;
  };
  const bytes = new DataView(memory.buffer);
  bytes.setUint32(4096, 0x0c22, true); // GL_COLOR_CLEAR_VALUE
  for (const pid of [7,8,7]) {
    expect(imports.env.host_gl_query(pid, 4, 4096, 4, 8192, 16)).toBe(16);
    expect([...new Float32Array(memory.buffer,8192,4)])
      .toEqual(pid === 7 ? [0.125,0.25,0.375,1] : [0.5,0.625,0.75,1]);
  }
});

it.each([4,8] as const)("completion queries preflight before native work at wasm%d widths", (width) => {
  const {kernel,memory} = fullKernelHarness({}, {}, width);
  const native = vi.fn();
  kernel.gl.bind({pid:7,cmdbufAddr:4096,cmdbufLen:4096});
  kernel.gl.get(7)!.gl = new Proxy({}, {get() { return native; }}) as WebGL2RenderingContext;
  const imports = kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
  const ptr = (value:number) => width === 8 ? BigInt(value) : value;
  const output = new Uint8Array(memory.buffer,8192,4); output.fill(0xa5);
  expect(imports.env.host_gl_query(7,QOP_FINISH,ptr(4096),ptr(4),ptr(0),ptr(0))).toBe(-22);
  expect(imports.env.host_gl_query(7,QOP_FINISH,ptr(0),ptr(0),ptr(8192),ptr(4))).toBe(-22);
  expect([...output]).toEqual([0xa5,0xa5,0xa5,0xa5]);
  expect(native).not.toHaveBeenCalled();
});

it.each([4,8] as const)("capture queries reserve custody only after the full wasm%d destination preflight",(width)=>{
  const {kernel,memory}=fullKernelHarness({}, {}, width);
  kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
  const b=kernel.gl.get(7,0)!,program={};b.contextId=21;b.programs.set(20,program);b.programShaders.set(20,new Set());
  b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null,getProgramParameter:()=>true},
    {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
  const retained=vi.spyOn(kernel.gl,"retainContextExecution");
  const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
  const ptr=(n:number)=>width===8?BigInt(n):n;
  new Uint32Array(memory.buffer,4096,2).set([1,20]);
  expect(imports.env.host_gl_query(7,QOP_PROGRAM_CAPTURE,ptr(4096),ptr(8),ptr(memory.buffer.byteLength-2),ptr(16),0)).toBe(-14);
  expect(retained).not.toHaveBeenCalled();expect(b.programQueryPins.size).toBe(0);
  expect(imports.env.host_gl_query(7,QOP_PROGRAM_CAPTURE,ptr(4096),ptr(8),ptr(8192),ptr(16),0)).toBe(16);
  expect([...new Uint32Array(memory.buffer,8192,4)]).toEqual([0,1,1,0x47514c33]);
  expect(retained).toHaveBeenCalledTimes(1);expect(b.programQueryPins.get(program)).toBe(1);
  new Uint32Array(memory.buffer,4096,2).set([3,1]);
  expect(imports.env.host_gl_query(7,QOP_PROGRAM_CAPTURE,ptr(4096),ptr(8),ptr(8192),ptr(16),0)).toBe(16);
  expect([...new Uint32Array(memory.buffer,8192,4)]).toEqual([0,1,0,0x47514c33]);
  expect(retained).toHaveBeenCalledTimes(1);expect(b.programQueryPins.size).toBe(0);
  kernel.gl.destroyContext(7,0);
});

it.each([4,8] as const)("capture reservation OOM remains ordinary and leaves the wasm%d context alive",(width)=>{
  const {kernel,memory}=fullKernelHarness({}, {}, width);
  kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
  const b=kernel.gl.get(7,0)!;b.contextId=21;b.programs.set(20,{});
  b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null,getProgramParameter:()=>true},
    {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
  vi.spyOn(kernel.gl,"retainContextExecution").mockReturnValue(null);
  const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
  const ptr=(n:number)=>width===8?BigInt(n):n;
  new Uint32Array(memory.buffer,4096,2).set([1,20]);
  expect(imports.env.host_gl_query(7,QOP_PROGRAM_CAPTURE,ptr(4096),ptr(8),ptr(8192),ptr(16),0)).toBe(16);
  expect([...new Uint32Array(memory.buffer,8192,4)]).toEqual([1,0,0,0x47514c33]);
  expect(b.errors).toContain(0x505);expect(b.contextId).toBe(21);expect(b.currentProgram).toBeNull();
  expect(b.programQueryPins.size).toBe(0);kernel.gl.destroyContext(7,0);
});

it.each([4,8] as const)("journal controls preflight before custody at wasm%d width and keep recovery native-free",(width)=>{
 const {kernel,memory}=fullKernelHarness({}, {}, width);
 kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
 const b=kernel.gl.get(7,0)!;b.contextId=21;
 b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null},
   {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
 const retained=vi.spyOn(kernel.gl,"retainContextExecution");
 const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
 const ptr=(n:number)=>width===8?BigInt(n):n;
 new Uint32Array(memory.buffer,4096,3).set([1,1,4]);
 expect(imports.env.host_gl_query(7,QOP_PROGRAM_JOURNAL,ptr(4096),ptr(12),ptr(memory.buffer.byteLength-2),ptr(48),0)).toBe(-14);
 expect(retained).not.toHaveBeenCalled();expect(b.programJournal).toBeUndefined();
 expect(imports.env.host_gl_query(7,QOP_PROGRAM_JOURNAL,ptr(4096),ptr(12),ptr(8192),ptr(48),0)).toBe(48);
 expect([...new Uint32Array(memory.buffer,8192,12)]).toEqual([0,1,1,1,4,0,0,0,0,0,0,0x47514c33]);
 expect(retained).toHaveBeenCalledTimes(1);
 const native=vi.spyOn(b.gl!,"getError").mockImplementation(()=>{throw new Error("read-only native drain");});
 const restore=vi.spyOn(kernel.gl.cpuImages,"prepare");
 new Uint32Array(memory.buffer,4096,1).set([6]);
 expect(imports.env.host_gl_query(7,QOP_PROGRAM_JOURNAL,ptr(4096),ptr(4),ptr(8192),ptr(48),0)).toBe(48);
 expect(retained).toHaveBeenCalledTimes(1);expect(native).not.toHaveBeenCalled();expect(restore).not.toHaveBeenCalled();
 expect(b.programJournalControl.receipt.buffer).not.toBe(memory.buffer);
 native.mockRestore();restore.mockRestore();kernel.gl.destroyContext(7,0);
});

it.each([4,8] as const)("journal metadata preserves partial uploads and older flags through the wasm%d import",width=>{
 const {kernel,memory}=fullKernelHarness({}, {}, width);
 kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
 const b=kernel.gl.get(7,0)!;b.contextId=21;
 b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null},
   {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
 const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
 const ptr=(n:number)=>width===8?BigInt(n):n;
 const upload={} as NonNullable<typeof b.uniformUpload>,compressed={} as NonNullable<typeof b.compressedUpload>;
 b.uniformUpload=upload;b.compressedUpload=compressed;b.errors=[0x500];
 const query=(words:number[],out=8192)=>{
  new Uint32Array(memory.buffer,4096,words.length).set(words);
  return imports.env.host_gl_query(7,QOP_PROGRAM_JOURNAL,ptr(4096),ptr(words.length*4),ptr(out),ptr(48),0);
 };
 expect(query([6])).toBe(48);
 expect(query([1,1,4],memory.buffer.byteLength-2)).toBe(-14);
 expect(b.uniformUpload).toBe(upload);expect(b.compressedUpload).toBe(compressed);expect(b.errors).toEqual([0x500]);
 expect(query([6,123])).toBe(-22);
 expect(b.uniformUpload).toBe(upload);expect(b.errors).toEqual([0x500]);
 const native=vi.spyOn(b.gl,"getError").mockImplementation(()=>{throw new Error("metadata read sampled native errors");});
 try{expect(query([6])).toBe(48);expect(query([7,123])).toBe(48);expect(native).not.toHaveBeenCalled();}
 finally{native.mockRestore();}
 expect(query([1,1,4])).toBe(48);
 expect(b.uniformUpload).toBe(upload);expect(b.compressedUpload).toBe(compressed);expect(b.errors).toEqual([0x500]);
 markRendererReset(b);
 const lostNative=vi.spyOn(b.gl,"getError").mockImplementation(()=>{throw new Error("reset recovery sampled native errors");});
 try{expect(query([6])).toBe(48);expect(query([7,1])).toBe(48);expect(lostNative).not.toHaveBeenCalled();}
 finally{lostNative.mockRestore();}
 expect(rendererLost(b)).toBe(true);expect(b.uniformUpload).toBe(upload);expect(b.compressedUpload).toBe(compressed);
 b.uniformUpload=null;b.compressedUpload=null;kernel.gl.destroyContext(7,0);
});

it.each([4,8] as const)("ordinary query destination preflight precedes upload interruption at wasm%d width",width=>{
 const {kernel,memory}=fullKernelHarness({}, {}, width);
 kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
 const b=kernel.gl.get(7,0)!;b.contextId=21;
 const finish=vi.fn();
 b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null,finish},
   {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
 const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
 const ptr=(n:number)=>width===8?BigInt(n):n,upload={} as NonNullable<typeof b.uniformUpload>;
 b.uniformUpload=upload;b.errors=[0x500];
 expect(imports.env.host_gl_query(7,QOP_GET_ERROR,ptr(0),ptr(0),ptr(memory.buffer.byteLength-2),ptr(4),0)).toBe(-14);
 expect(b.uniformUpload).toBe(upload);expect(b.errors).toEqual([0x500]);
 expect(imports.env.host_gl_query(7,QOP_FINISH,ptr(0),ptr(0),ptr(0),ptr(0),0)).toBe(-5);
 expect(b.uniformUpload).toBeNull();expect(b.errors).toEqual([0x500,0x502]);expect(finish).not.toHaveBeenCalled();
 kernel.gl.destroyContext(7,0);
});

it.each([4,8] as const)("lifecycle journal import confines metadata and preserves transfers at wasm%d width",width=>{
 const {kernel,memory}=fullKernelHarness({}, {}, width);
 kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
 const b=kernel.gl.get(7,0)!;b.contextId=21;
 b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null},
   {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
 const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
 const ptr=(n:number)=>width===8?BigInt(n):n;
 const query=(op:number,words:number[],out=8192)=>{
  new Uint32Array(memory.buffer,4096,words.length).set(words);
  return imports.env.host_gl_query(7,op,ptr(4096),ptr(words.length*4),ptr(out),ptr(48),0);
 };
 expect(query(QOP_PROGRAM_JOURNAL,[1,1,4])).toBe(48);
 const journal=b.programJournal!,execute=vi.spyOn(journal,"execute"),retain=vi.spyOn(kernel.gl,"retainContextExecution");
 const upload={} as NonNullable<typeof b.uniformUpload>;b.uniformUpload=upload;b.errors=[0x500];
 const native=vi.spyOn(b.gl,"getError").mockImplementation(()=>{throw new Error("lifecycle read native drain");});
 try {
  expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[6],memory.buffer.byteLength-2)).toBe(-14);
  for(const words of [[1,2,4],[2,2,1],[4,2,1,1],[5,2]])expect(query(QOP_PROGRAM_JOURNAL_BARRIER,words)).toBe(-22);
  expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[6])).toBe(48);
  expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[7,journal.id])).toBe(48);expect(native).not.toHaveBeenCalled();
 }finally{native.mockRestore();}
 expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[3,2,1,journal.id,0,1,0,1,0,0,0])).toBe(48);
 expect(execute).not.toHaveBeenCalled();expect(retain).not.toHaveBeenCalled();
 expect(b.uniformUpload).toBe(upload);expect(b.errors).toEqual([0x500]);
 markRendererReset(b);
 const lostNative=vi.spyOn(b.gl,"getError").mockImplementation(()=>{throw new Error("lifecycle recovery sampled lost renderer");});
 try {
  expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[6])).toBe(48);
  expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[7,journal.id])).toBe(48);
  expect(query(QOP_PROGRAM_JOURNAL_BARRIER,[3,3,1,journal.id,1,2,0,2,0,0,0])).toBe(-19);
  expect(b.programJournalControl.receipt[1]).toBe(2);expect(lostNative).not.toHaveBeenCalled();
 }finally{lostNative.mockRestore();}
 expect(rendererLost(b)).toBe(true);expect(b.uniformUpload).toBe(upload);
 b.uniformUpload=null;kernel.gl.destroyContext(7,0);
});

for(const kind of ["unexpected","reset"] as const)it.each([4,8] as const)(`journal ${kind} failure preserves the host fault policy at wasm%d width`,width=>{
 const onHostFault=vi.fn(),{kernel,memory}=fullKernelHarness({}, {onHostFault}, width);
 kernel.gl.bind({pid:7,sessionId:0,cmdbufAddr:4096,cmdbufLen:4096});
 const b=kernel.gl.get(7,0)!;b.contextId=21;
 b.gl=new Proxy({getError:()=>0,isContextLost:()=>false,getParameter:()=>null},
  {get:(o,k)=>Reflect.get(o,k)??(()=>null)}) as unknown as WebGL2RenderingContext;
 const imports=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
 const ptr=(n:number)=>width===8?BigInt(n):n;
 const query=(words:number[])=>{
  new Uint32Array(memory.buffer,4096,words.length).set(words);
  return imports.env.host_gl_query(7,QOP_PROGRAM_JOURNAL,ptr(4096),ptr(words.length*4),ptr(8192),ptr(48),0);
 };
 expect(query([1,1,4])).toBe(48);
 const journal=b.programJournal!,original=journal.publish.bind(journal);
 const cause=kind==="reset"?new NativeContextReset("controlled import reset"):new Error("controlled import publication failure");
 const publish=vi.spyOn(journal,"publish").mockImplementation((...args)=>{
  expect(original(...args)).toBe(true);
  if(kind==="reset")markRendererReset(b);
  throw cause;
 });
 new Uint8Array(memory.buffer,8192,48).fill(0xa5);
 try{
  const mutation=()=>query([3,2,2,journal.id,0,1,0,1,0,0,0,journal.id,1,2,0,2,0,0,0]);
  if(kind==="unexpected"){
   let thrown:unknown;try{mutation();}catch(error){thrown=error;}
   expect(thrown).toBeInstanceOf(NativeGlFault);expect(onHostFault).toHaveBeenCalledExactlyOnceWith(thrown);
   expect((thrown as Error).cause).toBe(cause);
  }else{expect(mutation()).toBe(-19);expect(onHostFault).not.toHaveBeenCalled();expect(rendererLost(b)).toBe(true);}
  expect([...new Uint8Array(memory.buffer,8192,48)]).toEqual(new Array(48).fill(0xa5));
  expect(b.programJournalControl.receipt.slice(0,3)).toEqual(new Uint32Array([2,2,3]));
  expect(journal.publishedTicket).toBe(1);expect(publish).toHaveBeenCalledTimes(1);
 }finally{publish.mockRestore();kernel.gl.destroyContext(7,0);}
});


describe("explicit grouped process byte imports", () => {
  it.each([4, 8] as const)("keeps native copy, comparison and wait publication with an explicit source at width %i", width => {
    const process = new WebAssembly.Memory({ initial: 2, maximum: 3, shared: true });
    recordComparisonMemoryShape(process, 4, true, 3);
    const legacy = vi.fn(() => { throw new Error("Legacy lookup must not run"); });
    const changed = vi.fn();
    const callbacks = {
      getProcessMemory: legacy,
      getProcessAddressSpace(pid: number) {
        expect(this).toBe(callbacks);
        return pid === 7 ? process : undefined;
      },
      onProcessMemoryChanged: changed,
    };
    const { kernel, memory } = kernelHarness({}, width, {}, callbacks);
    const { env } = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => any> };
    const ptr = (value: number) => width === 8 ? BigInt(value) : value;
    new Uint8Array(memory.buffer, 4096, 4).set([11, 22, 33, 44]);
    expect(env.host_proc_write_bytes(7, 65534n, ptr(4096), 4)).toBe(0);
    expect([...new Uint8Array(process.buffer, 65534, 4)]).toEqual([11, 22, 33, 44]);
    expect(env.host_proc_read_bytes(7, 65534n, ptr(8192), 4)).toBe(0);
    expect([...new Uint8Array(memory.buffer, 8192, 4)]).toEqual([11, 22, 33, 44]);
    // An explicit native source must still reach the fixed read-only Wasm
    // comparator, rather than turn every comparison into an owned-read retry.
    expect(env.host_proc_compare_bytes(7, 65534n, ptr(4096), 4)).toBe(0);
    new Uint8Array(process.buffer)[65535] ^= 1;
    expect(env.host_proc_compare_bytes(7, 65534n, ptr(4096), 4)).toBe(1);
    expect(env.host_publish_wait_completion(7, 64n, -99n, 4)).toBe(0);
    const result = new DataView(process.buffer);
    expect(result.getBigInt64(64 + 56, true)).toBe(-99n);
    expect(result.getUint32(64 + 64, true)).toBe(4);
    expect(Atomics.load(new Int32Array(process.buffer), 64 / 4)).toBe(2);
    expect(changed).toHaveBeenCalledTimes(2);
    expect(env.host_publish_wait_completion(8, 64n, 1n, 0)).toBe(-3);
    expect(env.host_proc_read_bytes(8, 0n, ptr(8192), 4)).toBe(-14);
    expect(env.host_proc_write_bytes(8, 0n, ptr(4096), 4)).toBe(-14);
    expect(env.host_proc_compare_bytes(8, 0n, ptr(4096), 4)).toBe(-14);
    expect(env.host_proc_validate_range(7, 0n, 2 * 65536, 2)).toBe(0);
    expect(env.host_proc_validate_range(8, 0n, 0, 2)).toBe(-14);
    expect(legacy).not.toHaveBeenCalled();
  });
  it.each([false, true])("refuses absent or failed explicit custody without falling back (throw=%s)", throws => {
    const decoy = new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
    new Uint8Array(decoy.buffer).fill(0xa5);
    const legacy = vi.fn(() => decoy);
    const { kernel, memory } = kernelHarness({}, 4, {}, {
      getProcessMemory: legacy,
      getProcessAddressSpace: () => { if (throws) throw new RangeError('retired'); return undefined; },
    });
    const { env } = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => any> };
    for (const name of ['host_proc_write_bytes', 'host_proc_read_bytes', 'host_proc_compare_bytes']) {
      expect(env[name](7, 0n, 4096, 4)).toBe(-14);
    }
    expect(env.host_proc_validate_range(7, 0n, 4, 2)).toBe(-14);
    expect(legacy).not.toHaveBeenCalled();
    expect([...new Uint8Array(decoy.buffer, 0, 4)]).toEqual([0xa5, 0xa5, 0xa5, 0xa5]);
  });
  function grouped(onHostFault?: (fault: Error) => void) {
    const process = new WebAssembly.Memory({ initial: 8, maximum: 8, shared: true });
    const words = new Uint32Array(process.buffer), root = 65536, pte = root / 4 + 16;
    words[root / 4] = 2; words[pte] = 4 * 65536 | 3; words[pte + 1] = 6 * 65536 | 3;
    const access = new GroupProcessAddressSpace({ memory: process, root, maximumPages: 16, assertLive: () => {} });
    const { kernel, memory } = kernelHarness({}, 4, {}, { getProcessAddressSpace: () => access, onHostFault });
    const imports = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => any> };
    return { process, words, pte, access, kernelMemory: memory, env: imports.env };
  }
  it("names a kernel copy-out that reaches an unbroken copy-on-write page", () => {
    const process = new WebAssembly.Memory({ initial: 8, maximum: 8, shared: true });
    const words = new Uint32Array(process.buffer), root = 65536, pte = root / 4 + 16;
    // Page 1 is a writable copy-on-write alias of frame 6.
    words[root / 4] = 2; words[pte] = 4 * 65536 | 3; words[pte + 1] = 6 * 65536 | 4 | 3;
    // Inside a kernel entry the source's kernel break refuses to re-enter.
    const access = new GroupProcessAddressSpace({ memory: process, root, maximumPages: 16, assertLive: () => {},
      breakCopyOnWrite: () => { throw new KernelReentrantEntryError("kernel_memory_group_break_cow", "kernel_handle_channel"); } });
    const diagnostics: HostDiagnostic[] = [];
    const { kernel, memory } = kernelHarness({}, 4, {}, {
      getProcessAddressSpace: () => access,
      onHostDiagnostic: (diagnostic: HostDiagnostic) => diagnostics.push(diagnostic),
    });
    const { env } = kernel.testAuthority.buildImportObject(memory) as { env: Record<string, (...args: any[]) => any> };
    new Uint8Array(memory.buffer, 4096, 4).set([1, 2, 3, 4]);
    // A page without the bit takes the copy-out silently.
    expect(env.host_proc_write_bytes(7, 16n, 4096, 4)).toBe(0);
    expect(diagnostics).toEqual([]);
    expect(env.host_proc_write_bytes(7, 65536n + 16n, 4096, 4)).toBe(-14);
    expect(diagnostics).toEqual([expect.objectContaining({ pid: 7, source: "copy-on-write",
      message: expect.stringContaining("runtime_core::copy_out") })]);
    expect([...new Uint8Array(process.buffer, 6 * 65536 + 16, 4)]).toEqual([0, 0, 0, 0]);
  });
  it("preserves direct completion for an explicit linear address-space adapter", () => {
    const process=new WebAssembly.Memory({initial:2,maximum:2,shared:true});
    const source=new LinearProcessAddressSpace(process);
    const {kernel,memory}=kernelHarness({},4,{}, {getProcessAddressSpace:()=>source});
    const {env}=kernel.testAuthority.buildImportObject(memory) as {env:Record<string,(...args:any[])=>any>};
    expect(env.host_publish_wait_completion(7,64n,23n,0)).toBe(0);
    const view=new DataView(process.buffer);
    expect(view.getBigInt64(64+56,true)).toBe(23n);
    expect(view.getUint32(64+64,true)).toBe(0);
    expect(source.atomicLoadI32(64)).toBe(2);
  });
  it("refuses direct grouped publication with or without participant Q contention", () => {
    const {access,env,process}=grouped();
    const words=new Int32Array(process.buffer);
    const channel=65536-60,q=G.MEMORY_GROUP_WAIT_HEADER / 4;
    access.fillBytes(channel,128,0xa5);
    const before=access.readBytes(channel,128);
    const wait=vi.spyOn(Atomics,'wait').mockImplementation(()=>{throw Error('Direct kernel completion must not block on Q');});
    Atomics.store(words,q,1);
    try {
      // The existing Rust caller treats a nonzero import return as NOT
      // published and queues the result for the actual Rust completion owner.
      const result=env.host_publish_wait_completion(7,BigInt(channel),23n,0);
      expect(wait).not.toHaveBeenCalled();
      expect(result).toBe(-3);
      expect(access.readBytes(channel,128)).toEqual(before);
      expect(Atomics.load(words,q)).toBe(1);
      Atomics.store(words,q,0);
      expect(env.host_publish_wait_completion(7,BigInt(channel),23n,0)).toBe(-3);
      expect(access.readBytes(channel,128)).toEqual(before);
    } finally {Atomics.store(words,q,0);Atomics.notify(words,q);wait.mockRestore();}
  });
  it("leaves scattered virtual channel pages untouched by the ordinary-only import", () => {
    const { access, env } = grouped();
    const channel = 65536 - 60;
    access.fillBytes(channel, 68, 0xa5);
    expect(env.host_publish_wait_completion(7, BigInt(channel), -23n, 4)).toBe(-3);
    expect([...access.readBytes(channel, 68)]).toEqual(new Array(68).fill(0xa5));
  });
  it("validates the exact virtual extent without copying or using physical capacity", () => {
    const { access, env } = grouped();
    const read = vi.spyOn(access, "readBytes"), write = vi.spyOn(access, "writeBytes");
    expect(env.host_proc_validate_range(7, 0n, 2 * 65536, 2)).toBe(0);
    expect(env.host_proc_validate_range(7, 2n * 65536n, 0, 2)).toBe(0);
    for (const [address, length] of [[2n * 65536n, 1], [0n, 8 * 65536],
      [-1n, 0], [(1n << 32n), 1]] as const) {
      expect(env.host_proc_validate_range(7, address, length, 2)).toBe(-14);
    }
    expect(read).not.toHaveBeenCalled(); expect(write).not.toHaveBeenCalled();
    access.detachHostAccess();
    expect(env.host_proc_validate_range(7, 0n, 0, 2)).toBe(-14);
  });
  it("preflights the requested access across every mapped page before an I/O effect", () => {
    const { access, env, words, pte, process } = grouped();
    const read = vi.spyOn(access, "readBytes"), write = vi.spyOn(access, "writeBytes");
    new Uint8Array(process.buffer, 4 * 65536, 65536).fill(0xa5);
    words[pte] = 4 * 65536 | 1; // readable source, unwritable destination
    expect(env.host_proc_validate_range(7, 0n, 4, 1)).toBe(0);
    expect(env.host_proc_validate_range(7, 0n, 4, 2)).toBe(-14);
    words[pte] = 4 * 65536 | 2; // writable destination need not be readable
    expect(env.host_proc_validate_range(7, 0n, 4, 2)).toBe(0);
    expect(env.host_proc_validate_range(7, 0n, 4, 1)).toBe(-14);
    words[pte] = 4 * 65536 | 3;
    for (const denied of [0, 6 * 65536, 6 * 65536 | 1]) {
      words[pte + 1] = denied;
      expect(env.host_proc_validate_range(7, 65534n, 4, 2)).toBe(-14);
    }
    for (const invalid of [0, 3, -1, 8, undefined]) {
      expect(env.host_proc_validate_range(7, 0n, 4, invalid)).toBe(-22);
    }
    expect(read).not.toHaveBeenCalled(); expect(write).not.toHaveBeenCalled();
    expect(new Uint8Array(process.buffer, 4 * 65536, 4)).toEqual(new Uint8Array(4).fill(0xa5));
  });
  it("refuses completion before changing an inaccessible status or result", () => {
    const { access, words, pte, env } = grouped();
    const channel = 65536 - 4;
    access.fillBytes(channel, 68, 0xa5);
    words[pte] = 4 * 65536 | 1;
    expect(env.host_publish_wait_completion(7, BigInt(channel), 1n, 0)).toBe(-3);
    expect([...access.readBytes(channel, 68)]).toEqual(new Array(68).fill(0xa5));
    words[pte] = 4 * 65536 | 3;
    expect(env.host_publish_wait_completion(7, (1n << 32n) + BigInt(channel), 1n, 0)).toBe(-3);
  });
  it("refuses direct publication without interpreting a grouped wait queue", () => {
    const onHostFault = vi.fn(), { access, words, env } = grouped(onHostFault);
    const q = 4112 / 4, node = 8192;
    words[q + 1] = node; words[q + 2] = node; words[q + 4] = 1;
    words[node / 4] = 1; words[node / 4 + 1] = node;
    expect(env.host_publish_wait_completion(7, 0n, 1n, 0)).toBe(-3);
    expect(onHostFault).not.toHaveBeenCalled(); expect(access.atomicLoadI32(0)).toBe(0);
    expect([words[q + 1], words[q + 2], words[q + 4], words[node / 4], words[node / 4 + 1]])
      .toEqual([node, node, 1, 1, node]);
  });
  it("copies scattered virtual bytes through the authenticated kernel destination", () => {
    const { access, kernelMemory, env } = grouped();
    new Uint8Array(kernelMemory.buffer, 4096, 4).set([1, 2, 3, 4]);
    expect(env.host_proc_write_bytes(7, 65534n, 4096, 4)).toBe(0);
    expect([...access.readBytes(65534, 4)]).toEqual([1, 2, 3, 4]);
    expect(env.host_proc_read_bytes(7, 65534n, 8192, 4)).toBe(0);
    expect([...new Uint8Array(kernelMemory.buffer, 8192, 4)]).toEqual([1, 2, 3, 4]);
  });
  it("refuses a high guest address without aliasing its low32bits", () => {
    const { access, kernelMemory, env } = grouped();
    access.fillBytes(128, 4, 0xa5); new Uint8Array(kernelMemory.buffer, 8192, 4).fill(0x5a);
    expect(env.host_proc_write_bytes(7, (1n << 32n) + 128n, 8192, 4)).toBe(-14);
    expect(env.host_proc_read_bytes(7, (1n << 32n) + 128n, 8192, 4)).toBe(-14);
    expect([...access.readBytes(128, 4)]).toEqual([0xa5, 0xa5, 0xa5, 0xa5]);
    expect([...new Uint8Array(kernelMemory.buffer, 8192, 4)]).toEqual([0x5a, 0x5a, 0x5a, 0x5a]);
  });
  it("proves the Rust range before any process read and preflights writes", () => {
    const { access, words, pte, kernelMemory, env } = grouped();
    const read = vi.spyOn(access, "readBytes");
    expect(env.host_proc_read_bytes(7, 0n, 0, 1)).toBe(-14); expect(read).not.toHaveBeenCalled();
    access.fillBytes(65534, 4, 9); words[pte + 1] = 6 * 65536 | 1;
    new Uint8Array(kernelMemory.buffer, 4096, 4).fill(1);
    expect(env.host_proc_write_bytes(7, 65534n, 4096, 4)).toBe(-14);
    expect([...access.readBytes(65534, 4)]).toEqual([9, 9, 9, 9]);
  });
  it("requests the owned snapshot path and refuses retired bindings", () => {
    const { access, env } = grouped();
    expect(env.host_proc_compare_bytes(7, 0n, 4096, 4)).toBe(2);
    expect(env.host_proc_compare_bytes(7, 0n, 0, 4)).toBe(-14);
    access.detachHostAccess();
    expect(env.host_proc_compare_bytes(7, 0n, 4096, 4)).toBe(-14);
    expect(env.host_proc_read_bytes(7, 0n, 4096, 4)).toBe(-14);
    expect(env.host_proc_write_bytes(7, 0n, 4096, 4)).toBe(-14);
  });
});
