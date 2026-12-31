import { describe, expect, it, vi } from "vitest";

import {
  createWasmPosixKernelTestHarness,
  WasmPosixKernel,
  type KernelCallbacks,
} from "../src/kernel";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

const ENOSYS = 38;
const EIO = 5;

/** Write a URI into kernel memory and return its (pointer, length) pair.
 *
 * The seam now takes an ADDRESS, so a test of it has to put one somewhere the
 * import can read. 256 is chosen to sit well below the 4096 the destination
 * tests use, so a URI and a destination never overlap. */
function writeUri(memory: WebAssembly.Memory, uri: string, at = 256): [number, number] {
  const bytes = new TextEncoder().encode(uri);
  new Uint8Array(memory.buffer, at, bytes.byteLength).set(bytes);
  return [at, bytes.byteLength];
}

/**
 * Mirrors the `kernelHarness` helper used by the `host_read`/`host_pread`
 * import tests in kernel-public-scratch.test.ts, scoped to what
 * the resolution and storage imports need: a real Memory the
 * destination-factory can validate the pointer/capacity pair against.
 */
function kernelHarness(
  exports: Record<string, unknown> = {},
  pointerWidth: 4 | 8 = 4,
  callbacks: KernelCallbacks = {},
): { kernel: WasmPosixKernel & Record<string, any>; memory: WebAssembly.Memory } {
  const memory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const kernel = createWasmPosixKernelTestHarness({
    memory,
    callbacks,
    pointerWidth,
    instance: createKernelScratchTestInstance(
      pointerWidth,
      memory,
      () => ({ ...exports }),
      (capacity) => {
        const allocator = exports.kernel_alloc_scratch;
        if (typeof allocator !== "function") {
          throw new Error("missing test implementation for kernel_alloc_scratch");
        }
        return Reflect.apply(allocator, undefined, [capacity]) as number | bigint;
      },
      4,
      [],
    ),
  }) as WasmPosixKernel & Record<string, any>;
  return { kernel, memory };
}

function importsOf(
  kernel: WasmPosixKernel & Record<string, any>,
  memory: WebAssembly.Memory,
): { env: Record<string, (...args: any[]) => any> } {
  return kernel.testAuthority.buildImportObject(memory) as {
    env: Record<string, (...args: any[]) => any>;
  };
}

describe("host storage and resolution import seams", () => {
  it.each([4, 8] as const)("shares one isolated image and disk staging backing and recovers from storage detachment for width %s", width => {
    const { kernel, memory } = kernelHarness({}, width);
    const imports = importsOf(kernel, memory);
    const buffers = new Set<ArrayBufferLike>();
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    const pointer = width === 8 ? 4096n : 4096;
    kernel.setRootfsImageProvider((_offset: bigint, bytes: Uint8Array) => {
      buffers.add(bytes.buffer); bytes.fill(0x39); return bytes.byteLength;
    });
    expect(imports.env.host_image_read(pointer, 4, 0, 0)).toBe(4);
    try {
      for (let file = 0; file < 3; file++) {
        const handle = kernel.openFiles.add({ readExactAt(_offset: bigint, bytes: Uint8Array) {
          buffers.add(bytes.buffer);
          expect(new Uint8Array(bytes.buffer).every(value => value === 0)).toBe(true);
          expect(imports.env.host_image_read(pointer, 4, 0, 0)).toBe(-EIO);
          bytes.fill(0x5a);
        } });
        expect(imports.env.host_disk_read(handle, 17n, pointer, 4)).toBe(0);
        expect([...new Uint8Array(memory.buffer, 4096, 4)]).toEqual(Array(4).fill(0x5a));
      }
      expect(buffers.size).toBe(1);
      const detaching = kernel.openFiles.add({ readExactAt(_offset: bigint, bytes: Uint8Array) {
        const backing = bytes.buffer as ArrayBuffer;
        structuredClone(backing, { transfer: [backing] });
      }, len: () => 0, writeAllAt: () => {}, flush: () => {}, truncate: () => {}, close: () => {} });
      expect(imports.env.host_disk_read(detaching, 17n, pointer, 4)).toBe(-EIO);
      expect([...new Uint8Array(memory.buffer, 4096, 4)]).toEqual(Array(4).fill(0x5a));
      expect(imports.env.host_image_read(pointer, 4, 0, 0)).toBe(4);
      expect([...new Uint8Array(memory.buffer, 4096, 4)]).toEqual(Array(4).fill(0x39));
    } finally { warning.mockRestore(); }
  });

  it.each([4, 8] as const)("replaces provider-detached image scratch and permits a later retry for width %s", width => {
    for (const result of [-EIO, 4]) {
      const { kernel, memory } = kernelHarness({}, width);
      const imports = importsOf(kernel, memory);
      const pointer = width === 8 ? 4096n : 4096;
      const destination = new Uint8Array(memory.buffer, 4096, 4);
      destination.fill(0x5a);
      kernel.setRootfsImageProvider((_offset: bigint, staged: Uint8Array) => {
        staged.fill(0xff);
        structuredClone(staged.buffer, { transfer: [staged.buffer] });
        return result;
      });
      expect(imports.env.host_image_read(pointer, 4, 0, 0)).toBe(result < 0 ? -EIO : -14);
      expect([...destination]).toEqual([0x5a, 0x5a, 0x5a, 0x5a]);
      const succeeding = vi.fn((_offset: bigint, staged: Uint8Array) => { staged.fill(0x39); return staged.byteLength; });
      kernel.setRootfsImageProvider(succeeding);
      expect(imports.env.host_image_read(pointer, 4, 0, 0)).toBe(4);
      expect([...destination]).toEqual([0x39, 0x39, 0x39, 0x39]);
      expect(succeeding).toHaveBeenCalledOnce();
    }
  });

  it.each([4, 8] as const)("reuses one cleared image staging backing without lending kernel memory for width %s", width => {
    const { kernel, memory } = kernelHarness({}, width);
    const imports = importsOf(kernel, memory);
    const buffers = new Set<ArrayBufferLike>();
    let retained: Uint8Array | undefined;
    kernel.setRootfsImageProvider((_offset: bigint, staged: Uint8Array) => {
      expect(staged.buffer).not.toBe(memory.buffer);
      expect(new Uint8Array(staged.buffer).every(value => value === 0)).toBe(true);
      buffers.add(staged.buffer);
      retained = staged;
      staged.fill(0x39);
      return staged.byteLength;
    });
    const pointer = width === 8 ? 4096n : 4096;
    for (let count = 0; count < 100; count += 1) {
      expect(imports.env.host_image_read(pointer, 4096, count, 0)).toBe(4096);
      retained!.fill(0xff);
      expect(new Uint8Array(memory.buffer, 4096, 4096).every(value => value === 0x39)).toBe(true);
    }
    expect(buffers.size).toBe(1);
    expect(imports.env.host_image_read(pointer, 65537, 0, 0)).toBe(65537);
    expect(buffers.size).toBe(2);
  });

  it.each([4, 8] as const)("refuses nested image scratch reuse without disturbing its outer read for width %s", width => {
    const { kernel, memory } = kernelHarness({}, width);
    const imports = importsOf(kernel, memory);
    const pointer = width === 8 ? 4096n : 4096;
    const nestedPointer = width === 8 ? 8192n : 8192;
    new Uint8Array(memory.buffer, 8192, 4).fill(0x5a);
    kernel.setRootfsImageProvider((_offset: bigint, staged: Uint8Array) => {
      staged.fill(0x39);
      expect(imports.env.host_image_read(nestedPointer, 4, 0, 0)).toBe(-EIO);
      return staged.byteLength;
    });
    expect(imports.env.host_image_read(pointer, 4, 0, 0)).toBe(4);
    expect([...new Uint8Array(memory.buffer, 4096, 4)]).toEqual([0x39, 0x39, 0x39, 0x39]);
    expect([...new Uint8Array(memory.buffer, 8192, 4)]).toEqual([0x5a, 0x5a, 0x5a, 0x5a]);
  });

  it.each([4, 8] as const)("keeps storage-read failures atomic and diagnostics bounded across files for pointer width %s", width => {
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      for (let file = 0; file < 3; file++) {
        const { kernel, memory } = kernelHarness({}, width);
        const imports = importsOf(kernel, memory);
        const destination = new Uint8Array(memory.buffer, 4096, 4);
        destination.fill(0x5a);
        const handle = kernel.openFiles.add({ readExactAt(_offset: bigint, staged: Uint8Array) {
          staged.fill(0xff);
          throw Object.assign(new Error("storage read failed"), { code: "EIO" });
        } });
        const pointer = width === 8 ? 4096n : 4096;
        expect(imports.env.host_disk_read(handle, 17n, pointer, 4)).toBe(-EIO);
        expect(imports.env.host_disk_read(handle, 18n, pointer, 4)).toBe(-EIO);
        expect([...destination]).toEqual([0x5a, 0x5a, 0x5a, 0x5a]);
      }
      expect(warning).toHaveBeenCalledTimes(3);
    } finally { warning.mockRestore(); }
  });

  it.each([4, 8] as const)("reports one image-provider failure without publishing partial bytes for pointer width %s", width => {
    const { kernel, memory } = kernelHarness({}, width);
    const imports = importsOf(kernel, memory);
    const destination = new Uint8Array(memory.buffer, 4096, 4);
    destination.fill(0x5a);
    const warning = vi.spyOn(console, "warn").mockImplementation(() => { throw new Error("diagnostic failure"); });
    try {
      kernel.setRootfsImageProvider((_offset: bigint, staged: Uint8Array) => {
        staged.fill(0xff);
        throw new Error("image transport failed");
      });
      const pointer = width === 8 ? 4096n : 4096;
      expect(imports.env.host_image_read(pointer, 4, 1, 1)).toBe(-EIO);
      expect(imports.env.host_image_read(pointer, 4, 2, 1)).toBe(-EIO);
      expect([...destination]).toEqual([0x5a, 0x5a, 0x5a, 0x5a]);
      expect(warning).toHaveBeenCalledOnce();
      expect(warning).toHaveBeenCalledWith(expect.stringContaining("provider failed at byte 4294967297 for 4 bytes"));
    } finally { warning.mockRestore(); }
  });

  it.each(["EDQUOT", "ENOSPC"])("reports host %s on the physical storage boundary", code => {
    const onHostDiagnostic = vi.fn();
    const { kernel, memory } = kernelHarness({}, 4, { onHostDiagnostic });
    const fail = () => { throw Object.assign(new Error("fixture storage failure"), { code }); };
    const handle = kernel.openFiles.add({ len: () => 0, readExactAt: fail, writeAllAt: fail, flush: fail, truncate: fail, close() {} });
    const imports = importsOf(kernel, memory);
    expect(imports.env.host_disk_write(handle, 0n, 4096, 1)).toBe(-28);
    expect(imports.env.host_disk_flush(handle)).toBe(-28);
    expect(onHostDiagnostic).toHaveBeenCalledOnce();
    expect(onHostDiagnostic).toHaveBeenCalledWith(expect.objectContaining({ source: "storage-capacity" }));
  });

  it.each([["EDQUOT", -28], ["ENOSPC", -28], ["EIO", -5]])("tells a program why a host file failed: %s", (code, errno) => {
    const { kernel, memory } = kernelHarness();
    const fail = () => { throw Object.assign(new Error("fixture file failure"), { code }); };
    Object.assign(kernel, { io: { ftruncate: fail, fsync: fail } });
    const imports = importsOf(kernel, memory);
    expect(imports.env.host_ftruncate(7n, 4n)).toBe(errno);
    expect(imports.env.host_fsync(7n)).toBe(errno);
  });

  it("reports ENOSYS from every resolution import until a resolution is installed", () => {
    const { kernel, memory } = kernelHarness();
    const imports = importsOf(kernel, memory);
    const [uriPtr, uriLen] = writeUri(memory, "https://example.invalid/a.zip");
    expect(imports.env.host_resolve_resource(1, uriPtr, uriLen, 4, 0, 0)).toBe(-ENOSYS);
    expect(imports.env.host_resolved_store_read(0, 0, 4096, 4)).toBe(-ENOSYS);
    expect(imports.env.host_resolved_store_write(0, 0, 4096, 4)).toBe(-ENOSYS);
    expect(() => imports.env.host_resolve_cancel(1)).not.toThrow();
  });

  it("passes the address, the full 64-bit size and the reload flag through verbatim", () => {
    const { kernel, memory } = kernelHarness();
    const imports = importsOf(kernel, memory);
    const resolve = vi.fn(() => 0);
    const cancel = vi.fn();
    kernel.setRootfsResolution({ resolve, cancel, failed: vi.fn() }, { readAt: () => 0, writeAt: () => 0, close() {} });
    const uri = "https://example.invalid/a.zip?q=1#x";
    const [uriPtr, uriLen] = writeUri(memory, uri);
    expect(imports.env.host_resolve_resource(9, uriPtr, uriLen, 0x14, 1, 1)).toBe(0);
    expect(resolve).toHaveBeenCalledWith(9, uri, 0x1_0000_0014, true);
    expect(imports.env.host_resolve_resource(10, uriPtr, uriLen, 0, 0x0020_0000, 0)).toBe(-75); // EOVERFLOW
    expect(resolve).toHaveBeenCalledOnce();
    imports.env.host_resolve_cancel(9);
    expect(cancel).toHaveBeenCalledWith(9);
    resolve.mockImplementation(() => { throw new Error("transport bug"); });
    expect(imports.env.host_resolve_resource(11, uriPtr, uriLen, 1, 0, 0)).toBe(-EIO);
  });

  it("hands kernel wake events to the installed handler and contains its failures", () => {
    const { kernel, memory } = kernelHarness();
    const imports = importsOf(kernel, memory);
    expect(() => imports.env.host_kernel_wake(3)).not.toThrow();
    const wake = vi.fn();
    const alarm = vi.fn();
    kernel.setKernelWake(wake, alarm);
    imports.env.host_kernel_alarm(250);
    expect(alarm).toHaveBeenCalledWith(250);
    imports.env.host_kernel_wake(1);
    imports.env.host_kernel_wake(2);
    expect(wake.mock.calls).toEqual([[1], [2]]);
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    wake.mockImplementation(() => { throw new Error("scheduler bug"); });
    expect(() => imports.env.host_kernel_wake(1)).not.toThrow();
    expect(error).toHaveBeenCalledOnce();
    error.mockRestore();
  });

  it("stages store reads into kernel memory exactly once, at the full 64-bit offset", () => {
    const { kernel, memory } = kernelHarness();
    const imports = importsOf(kernel, memory);
    let retained: Uint8Array | undefined;
    const readAt = vi.fn((offset: number, dest: Uint8Array) => {
      expect(offset).toBe(2 ** 32 + 3);
      expect(dest.buffer).not.toBe(memory.buffer);
      retained = dest;
      dest.set([0x41, 0x42]);
      return 2;
    });
    kernel.setRootfsResolution({ resolve: () => 0, cancel() {}, failed() {} }, { readAt, writeAt: () => 0, close() {} });
    expect(imports.env.host_resolved_store_read(3, 1, 4096, 4)).toBe(2);
    expect(new Uint8Array(memory.buffer, 4096, 4)).toEqual(new Uint8Array([0x41, 0x42, 0, 0]));
    retained![0] = 0x7f;
    expect(new Uint8Array(memory.buffer, 4096, 2)).toEqual(new Uint8Array([0x41, 0x42]));
  });

  it("refuses a store read larger than its destination without publishing bytes", () => {
    const { kernel, memory } = kernelHarness();
    const imports = importsOf(kernel, memory);
    kernel.setRootfsResolution({ resolve: () => 0, cancel() {}, failed() {} }, {
      readAt: (_offset: number, dest: Uint8Array) => { dest.fill(0x6b); return dest.byteLength + 1; },
      writeAt: () => 0, close() {},
    });
    new Uint8Array(memory.buffer, 4096, 8).fill(0xa5);
    expect(imports.env.host_resolved_store_read(0, 0, 4096, 4)).toBe(-EIO);
    expect(new Uint8Array(memory.buffer, 4096, 8)).toEqual(new Uint8Array(8).fill(0xa5));
  });

  it("writes kernel bytes into the store and reports exhausted host storage", () => {
    const onHostDiagnostic = vi.fn();
    const { kernel, memory } = kernelHarness({}, 4, { onHostDiagnostic });
    const imports = importsOf(kernel, memory);
    const written: Array<[number, number[]]> = [];
    let full = false;
    kernel.setRootfsResolution({ resolve: () => 0, cancel() {}, failed() {} }, {
      readAt: () => 0,
      writeAt: (offset: number, bytes: Uint8Array) => {
        if (full) throw Object.assign(new Error("quota"), { code: "ENOSPC" });
        written.push([offset, [...bytes]]);
        return bytes.byteLength;
      },
      close() {},
    });
    new Uint8Array(memory.buffer, 4096, 3).set([1, 2, 3]);
    expect(imports.env.host_resolved_store_write(5, 0, 4096, 3)).toBe(3);
    expect(written).toEqual([[5, [1, 2, 3]]]);
    full = true;
    expect(imports.env.host_resolved_store_write(8, 0, 4096, 3)).toBe(-28);
    expect(onHostDiagnostic).toHaveBeenCalledWith(expect.objectContaining({ source: "storage-capacity" }));
  });
});

it("reports native lazy-asset integrity rejection independently of a guest fallback", () => {
  const onHostDiagnostic = vi.fn();
  const { kernel, memory } = kernelHarness({}, 4, { onHostDiagnostic });
  const failed = vi.fn();
  kernel.setRootfsResolution({ resolve: () => 0, cancel() {}, failed }, { readAt: () => 0, writeAt: () => 0, close() {} });
  const uri = "https://fixture.invalid/font.ttf?private-token=secret";
  const [ptr, len] = writeUri(memory, uri);
  const { env } = importsOf(kernel, memory);
  env.host_resolution_failed(ptr, len, 110);
  expect(failed).toHaveBeenCalledWith(uri, 110);
  expect(onHostDiagnostic).not.toHaveBeenCalled();
  env.host_resolution_failed(ptr, len, 0);
  expect(failed).toHaveBeenCalledWith(uri, 0);
  expect(onHostDiagnostic).toHaveBeenCalledWith({ pid: 0, source: "vfs-integrity",
    message: expect.stringMatching(/size or SHA-256 mismatch.*font.ttf;.*EIO/) });
  expect(onHostDiagnostic.mock.calls[0][0].message).not.toContain("secret");
});
