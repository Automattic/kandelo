import { describe, expect, it, vi } from "vitest";
import { OpfsImageReader } from "../src/vfs/opfs-image-reader";
import { StorageCloseLedger } from "../src/kernel/storage-close-ledger";

const PAGE_BYTES = 64 * 1024;

describe("OpfsImageReader", () => {
  it("uses one ordinary bounce buffer and reads nothing by itself", async () => {
    const source = Uint8Array.from({ length: 2 * PAGE_BYTES + 17 }, (_, index) => index % 251);
    const buffers = new Set<ArrayBufferLike>();
    const read = vi.fn((destination: Uint8Array, { at }: { at: number }) => {
      expect(destination.buffer).not.toBeInstanceOf(SharedArrayBuffer);
      buffers.add(destination.buffer);
      const count = Math.min(7, destination.byteLength, source.length - at);
      destination.set(source.subarray(at, at + count));
      return count;
    });
    const close = vi.fn();
    const file = { createSyncAccessHandle: async () => ({ getSize: () => source.length, read, close }) } as unknown as FileSystemFileHandle;
    const reader = await OpfsImageReader.open(file);
    try {
      expect(read).not.toHaveBeenCalled();
      const destination = new Uint8Array(new SharedArrayBuffer(2 * PAGE_BYTES));
      expect(reader.readAt(3, destination)).toBe(7);
      expect(destination.subarray(0, 7)).toEqual(source.subarray(3, 10));
      source[3] ^= 1;
      expect(reader.readAt(3, destination)).toBe(7);
      expect(destination[0]).toBe(source[3]);
      expect(read).toHaveBeenCalledTimes(2);
      expect(buffers.size).toBe(1);
      expect(read.mock.calls.every(([destination]) => destination.byteLength <= PAGE_BYTES)).toBe(true);
    } finally { reader.close(); }
    expect(close).toHaveBeenCalledOnce();
  });

  it.each([false, true])("tracks validation cleanup before reader publication (close failure=%s)", async (closeFails) => {
    const ledger = new StorageCloseLedger();
    const close = vi.fn(() => {
      if (closeFails) throw new Error("image close refused");
    });
    const file = { createSyncAccessHandle: async () => ({ getSize: () => 0, close }) } as unknown as FileSystemFileHandle;
    await expect(OpfsImageReader.open(file, ledger)).rejects.toThrow(
      closeFails ? AggregateError : "invalid length",
    );
    expect(close).toHaveBeenCalledOnce();
    if (closeFails) expect(() => ledger.closeAll()).toThrow(AggregateError);
    else expect(() => ledger.closeAll()).not.toThrow();
    expect(close).toHaveBeenCalledOnce();
  });

  it.each([false, true])("accounts for an acquired image handle when retirement refuses registration (close failure=%s)", async (closeFails) => {
    const ledger = new StorageCloseLedger();
    await ledger.beginRetirement();
    const close = vi.fn(() => {
      if (closeFails) throw new Error("image close refused");
    });
    const file = { createSyncAccessHandle: async () => ({ getSize: () => 16, close }) } as unknown as FileSystemFileHandle;
    await expect(OpfsImageReader.open(file, ledger)).rejects.toThrow();
    expect(close).toHaveBeenCalledOnce();
    if (closeFails) expect(() => ledger.closeAll()).toThrow(AggregateError);
    else expect(() => ledger.closeAll()).not.toThrow();
  });

  it("retains an unpublished successful reader until explicit storage retirement", async () => {
    const ledger = new StorageCloseLedger();
    const close = vi.fn();
    const file = { createSyncAccessHandle: async () => ({ getSize: () => 16, close }) } as unknown as FileSystemFileHandle;
    const reader = await OpfsImageReader.open(file, ledger);
    ledger.closeAll();
    reader.close();
    expect(close).toHaveBeenCalledOnce();
  });

  it("reports the first underlying read failure without changing its errno or flooding diagnostics", async () => {
    const warning = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const reader = await OpfsImageReader.open({ createSyncAccessHandle: async () => ({
        getSize: () => PAGE_BYTES,
        read: () => { throw new Error("injected OPFS failure"); },
        close: () => {},
      }) } as unknown as FileSystemFileHandle);
      expect(reader.readAt(7, new Uint8Array(19))).toBe(-5);
      expect(reader.readAt(9, new Uint8Array(21))).toBe(-5);
      expect(warning).toHaveBeenCalledOnce();
      expect(warning).toHaveBeenCalledWith(expect.stringContaining("byte 7 for 19 bytes: Error: injected OPFS failure"));
      reader.close();
    } finally { warning.mockRestore(); }
  });

  it("rejects an empty image and reports read failures", async () => {
    let closed = false;
    const emptyFile = {
      createSyncAccessHandle: async () => ({
        getSize: () => 0,
        close: () => { closed = true; },
      }),
    } as unknown as FileSystemFileHandle;
    await expect(OpfsImageReader.open(emptyFile)).rejects.toThrow("invalid length");
    expect(closed).toBe(true);
    const failingFile = {
      createSyncAccessHandle: async () => ({
        getSize: () => 1,
        read: () => 0,
        close: () => {},
      }),
    } as unknown as FileSystemFileHandle;
    const reader = await OpfsImageReader.open(failingFile);
    expect(reader.readAt(0, new Uint8Array(1))).toBe(-5);
    reader.close();
  });

  it("reads sparse offsets beyond the 32-bit range without allocating the image", async () => {
    const length = 8 * 1024 * 1024 * 1024 + 17;
    const positions: number[] = [];
    const file = {
      createSyncAccessHandle: async () => ({
        getSize: () => length,
        read(destination: Uint8Array, options: { at: number }) {
          positions.push(options.at);
          destination.fill(options.at % 251);
          return destination.byteLength;
        },
        close: () => {},
      }),
    } as unknown as FileSystemFileHandle;
    const reader = await OpfsImageReader.open(file);
    const data = new Uint8Array(17);
    const offset = 4 * 1024 * 1024 * 1024 + 5;
    expect(reader.readAt(offset, data)).toBe(17);
    expect(data.every((byte) => byte === offset % 251)).toBe(true);
    expect(reader.readAt(length - 3, data)).toBe(3);
    expect(reader.readAt(length, data)).toBe(0);
    expect(reader.readAt(-1, data)).toBe(-22);
    expect(positions).toEqual([offset, length - 3]);
    reader.close();
    expect(reader.readAt(0, data)).toBe(-5);
  });
});
