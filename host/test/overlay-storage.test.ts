import { constants, linkSync, mkdtempSync, readFileSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import { HostFileSystem } from "../src/vfs/host-fs";
import { openNodeOverlayStorage } from "../src/vfs/node-overlay-storage";
import { OpfsOverlayStorageFile, OverlayStorageFile, OverlayStorageUnexpectedEofError } from "../src/vfs/overlay-storage";
import type { FileSystemBackend } from "../src/vfs/types";
import { StorageCloseLedger } from "../src/storage-close-ledger";

describe("private Node overlay storage", () => {
  it("keeps positioned writes and flushes on the underlying file until ledger close", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-private-overlay-"));
    const ledger = new StorageCloseLedger();
    try {
      const first = openNodeOverlayStorage(root, "volume", true, ledger);
      first.writeAllAt(4n, Uint8Array.of(7, 8));
      first.writeAllAt(1n, Uint8Array.of(3));
      first.truncate(5n);
      first.flush();
      ledger.closeAll();
      expect(() => first.len()).toThrow("EBADF");
      const reopened = openNodeOverlayStorage(root, "volume", false);
      try {
        const bytes = new Uint8Array(reopened.len());
        reopened.readExactAt(0n, bytes);
        expect([...bytes]).toEqual([0, 3, 0, 0, 7]);
      } finally {
        reopened.close();
      }
    } finally {
      ledger.closeAll();
      rmSync(root, { recursive: true, force: true });
    }
  });

  it.skipIf(!constants.O_NOFOLLOW)("refuses ambiguous names, final symlinks and multiply linked volumes", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-private-overlay-"));
    try {
      expect(() => openNodeOverlayStorage(root, "../volume", true)).toThrow(/one file name/);
      const first = openNodeOverlayStorage(root, "volume", true);
      first.close();
      symlinkSync("volume", join(root, "symlink"));
      expect(() => openNodeOverlayStorage(root, "symlink", false)).toThrow(/ELOOP/);
      linkSync(join(root, "volume"), join(root, "link"));
      expect(() => openNodeOverlayStorage(root, "volume", false)).toThrow(/multiple hard links/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("OverlayStorageFile", () => {
  it.each([false, true])("retains all Node maintenance acquisitions before publication and keeps failed closes unproven (%s)", (closeFails) => {
    const ledger = new StorageCloseLedger();
    let nextHandle = 0;
    const close = vi.fn((handle: number) => {
      if (closeFails && handle === 2) throw new Error("replacement close failed");
    });
    const backend = {
      open: () => ++nextHandle,
      fstat: () => ({ nlink: 1 }),
      close,
    } as unknown as FileSystemBackend;
    const selected = OverlayStorageFile.open(backend, "/selected", false, true, ledger);
    const selectedIndex = OverlayStorageFile.open(backend, "/index", false, true, ledger);
    const replacement = OverlayStorageFile.open(backend, "/replacement", true, true, ledger);
    const releaseLock = vi.fn();
    const cleanup = () => { ledger.closeAll(); releaseLock(); };
    if (closeFails) expect(cleanup).toThrow(AggregateError);
    else cleanup();
    expect(close.mock.calls).toEqual([[1], [2], [3]]);
    expect(() => selected.len()).toThrow("EBADF");
    expect(() => replacement.len()).toThrow("EBADF");
    expect(releaseLock).toHaveBeenCalledTimes(closeFails ? 0 : 1);
    if (closeFails) {
      expect(() => selectedIndex.close()).toThrow("replacement close failed");
      expect(cleanup).toThrow(AggregateError);
    } else selectedIndex.close();
    expect(close).toHaveBeenCalledTimes(3);
  });

  it("closes a refused Node acquisition exactly once before returning an error", async () => {
    const ledger = new StorageCloseLedger();
    await ledger.beginRetirement();
    const close = vi.fn();
    const backend = { open: () => 17, close } as unknown as FileSystemBackend;
    expect(() => OverlayStorageFile.open(backend, "/late", true, false, ledger)).toThrow("retiring");
    expect(close).toHaveBeenCalledExactlyOnceWith(17);
    expect(() => ledger.closeAll()).not.toThrow();
  });

  it("reopens a flushed journal through the Node backend", () => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-overlay-storage-"));
    try {
      const backend = new HostFileSystem(root);
      const first = OverlayStorageFile.open(backend, "/overlay.log");
      expect(first.len()).toBe(0);
      first.writeAllAt(0, Uint8Array.of(1, 2, 3, 4));
      first.flush();
      first.close();

      const second = OverlayStorageFile.open(backend, "/overlay.log");
      const bytes = new Uint8Array(4);
      second.readExactAt(0, bytes);
      expect([...bytes]).toEqual([1, 2, 3, 4]);
      second.truncate(2);
      second.flush();
      second.close();
      expect([...readFileSync(join(root, "overlay.log"))]).toEqual([1, 2]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("retries short positioned reads and writes without moving the offset", () => {
    let bytes = new Uint8Array(0);
    let flushes = 0;
    const backend = {
      open: () => 7,
      close: () => 0,
      fstat: () => ({ size: bytes.byteLength }),
      ftruncate: (_handle: number, length: number) => {
        bytes = bytes.slice(0, length);
      },
      fsync: () => { flushes++; },
      write: (_handle: number, source: Uint8Array, offset: number, length: number) => {
        const count = Math.min(2, length);
        const expanded = new Uint8Array(Math.max(bytes.byteLength, offset + count));
        expanded.set(bytes);
        expanded.set(source.subarray(0, count), offset);
        bytes = expanded;
        return count;
      },
      read: (_handle: number, destination: Uint8Array, offset: number, length: number) => {
        const count = Math.min(2, length, bytes.byteLength - offset);
        if (count <= 0) return 0;
        destination.set(bytes.subarray(offset, offset + count));
        return count;
      },
    } as unknown as FileSystemBackend;
    const storage = OverlayStorageFile.open(backend, "/overlay.log");
    storage.writeAllAt(3n, Uint8Array.of(5, 6, 7, 8, 9));
    storage.flush();
    expect(flushes).toBe(1);
    expect(storage.len()).toBe(8);
    const destination = new Uint8Array(5);
    storage.readExactAt(3n, destination);
    expect([...destination]).toEqual([5, 6, 7, 8, 9]);
    expect(() => storage.readExactAt(7, new Uint8Array(2))).toThrow(OverlayStorageUnexpectedEofError);
    expect(() => storage.writeAllAt(2 ** 53, Uint8Array.of(1))).toThrow(/EOVERFLOW/);
    storage.close();
    expect(() => storage.len()).toThrow(/EBADF/);
  });

  it("preserves ENOSPC after a partial Node journal write or failed flush", () => {
    const quotaFailure = Object.assign(new Error("disk full"), { code: "ENOSPC" });
    let written = 0;
    const backend = {
      open: () => 7,
      close: () => 0,
      write: (_handle: number, _source: Uint8Array, offset: number, length: number) => {
        if (offset !== 0) throw quotaFailure;
        written = Math.min(128, length);
        return written;
      },
      fsync: () => { throw quotaFailure; },
    } as unknown as FileSystemBackend;
    const storage = OverlayStorageFile.open(backend, "/overlay.log");
    let writeFailure: unknown;
    try {
      storage.writeAllAt(0, new Uint8Array(256));
    } catch (error) {
      writeFailure = error;
    }
    expect(writeFailure).toBe(quotaFailure);
    expect(written).toBe(128);
    let flushFailure: unknown;
    try {
      storage.flush();
    } catch (error) {
      flushFailure = error;
    }
    expect(flushFailure).toBe(quotaFailure);
    storage.close();
  });
});

describe("OpfsOverlayStorageFile", () => {
  it("opens an already-selected OPFS image without resolving a namespace or taking publication ownership", async () => {
    const ledger = new StorageCloseLedger();
    const close = vi.fn();
    const file = { createSyncAccessHandle: vi.fn(async () => ({ getSize: () => 17, close })) };
    const storage = await OpfsOverlayStorageFile.openHandle(file as unknown as FileSystemFileHandle, ledger);
    expect(storage.len()).toBe(17);
    expect(file.createSyncAccessHandle).toHaveBeenCalledOnce();
    ledger.closeAll();
    storage.close();
    expect(close).toHaveBeenCalledOnce();
  });

  it("does not close a refused image registration twice when the ledger already owns cleanup", async () => {
    const ledger = new StorageCloseLedger();
    await ledger.beginRetirement();
    const close = vi.fn();
    const file = { createSyncAccessHandle: async () => ({ getSize: () => 0, close }) };
    await expect(OpfsOverlayStorageFile.openHandle(file as unknown as FileSystemFileHandle, ledger)).rejects.toThrow(/retiring/);
    expect(close).toHaveBeenCalledOnce();
  });

  it.each(["journal", "index", "seal"] as const)("retains provisional %s handles before generation publication", async (suffix) => {
    const ledger = new StorageCloseLedger();
    const close = vi.fn();
    const file = { createSyncAccessHandle: async () => ({ getSize: () => 0, close }) };
    vi.stubGlobal("navigator", { storage: { getDirectory: async () => ({
      getDirectoryHandle: async () => ({ getFileHandle: async () => file }),
    }) } });
    try {
      const storage = await OpfsOverlayStorageFile.openFile("provisional", "g0", suffix, true, ledger);
      expect(storage).not.toBeNull();
      ledger.closeAll();
      storage!.close();
      expect(close).toHaveBeenCalledOnce();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it.each([false, true])("retains native close failures even if a provisional wrapper is forgotten (retiring=%s)", async (retiring) => {
    const ledger = new StorageCloseLedger();
    if (retiring) await ledger.beginRetirement();
    const close = vi.fn(() => { throw new Error("native journal close refused"); });
    const file = { createSyncAccessHandle: async () => ({ getSize: () => 0, close }) };
    vi.stubGlobal("navigator", { storage: { getDirectory: async () => ({
      getDirectoryHandle: async () => ({ getFileHandle: async () => file }),
    }) } });
    try {
      if (retiring) {
        await expect(OpfsOverlayStorageFile.openFile("provisional", "g0", "journal", true, ledger)).rejects.toThrow();
      } else {
        const storage = await OpfsOverlayStorageFile.openFile("provisional", "g0", "journal", true, ledger);
        expect(() => storage!.close()).toThrow("native journal close refused");
      }
      expect(() => ledger.closeAll()).toThrow(AggregateError);
      expect(close).toHaveBeenCalledOnce();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it.each(["root", "directory", "file", "access handle"] as const)(
    "preserves ENOSPC when OPFS %s opening exhausts quota",
    async (stage) => {
      const quotaFailure = new DOMException("quota exhausted", "QuotaExceededError");
      const file = {
        createSyncAccessHandle: async () => {
          if (stage === "access handle") throw quotaFailure;
          return { close: () => {} } as FileSystemSyncAccessHandle;
        },
      };
      const directory = {
        getFileHandle: async () => {
          if (stage === "file") throw quotaFailure;
          return file;
        },
      };
      const root = {
        getDirectoryHandle: async () => {
          if (stage === "directory") throw quotaFailure;
          return directory;
        },
      };
      vi.stubGlobal("navigator", {
        storage: {
          getDirectory: async () => {
            if (stage === "root") throw quotaFailure;
            return root;
          },
        },
      });
      try {
        await expect(OpfsOverlayStorageFile.openFile("quota-test", "g0", "journal", true))
          .rejects.toMatchObject({ code: "ENOSPC" });
      } finally {
        vi.unstubAllGlobals();
      }
    },
  );

  it("treats only an absent file as a missing generation", async () => {
    const notFound = new DOMException("file disappeared", "NotFoundError");
    let missing = true;
    const directory = {
      getFileHandle: async () => {
        if (missing) throw notFound;
        return { createSyncAccessHandle: async () => { throw notFound; } };
      },
    };
    vi.stubGlobal("navigator", {
      storage: { getDirectory: async () => ({ getDirectoryHandle: async () => directory }) },
    });
    try {
      await expect(OpfsOverlayStorageFile.openFile("missing", "g0", "journal", false))
        .resolves.toBeNull();
      missing = false;
      await expect(OpfsOverlayStorageFile.openFile("missing", "g0", "journal", false))
        .rejects.toThrow(/access handle/);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("maps OPFS quota failures to ENOSPC", async () => {
    const quotaFailure = new DOMException("quota exhausted", "QuotaExceededError");
    const access = {
      getSize: () => 0,
      write: () => { throw quotaFailure; },
      flush: () => { throw quotaFailure; },
      truncate: () => { throw quotaFailure; },
      close: () => {},
    } as unknown as FileSystemSyncAccessHandle;
    const file = { createSyncAccessHandle: async () => access };
    const directory = { getFileHandle: async () => file };
    const root = { getDirectoryHandle: async () => directory };
    vi.stubGlobal("navigator", { storage: { getDirectory: async () => root } });
    try {
      const storage = await OpfsOverlayStorageFile.open("quota-test");
      for (const operation of [
        () => storage.writeAllAt(0, Uint8Array.of(1)),
        () => storage.flush(),
        () => storage.truncate(0),
      ]) {
        expect(operation).toThrowError(/ENOSPC/);
      }
      storage.close();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it.each([[0xffff_fff8, "ENOSPC"], [0xffff_fff0, "EIO"], [2, "EIO"]] as const)(
    "maps invalid OPFS write count %d to %s",
    async (written, code) => {
      const write = vi.fn(() => written);
      const file = { createSyncAccessHandle: async () => ({ write, close() {} }) };
      const storage = await OpfsOverlayStorageFile.openHandle(file as unknown as FileSystemFileHandle);
      try {
        expect(() => storage.writeAllAt(0, Uint8Array.of(1))).toThrow(expect.objectContaining({ code }));
        expect(write).toHaveBeenCalledOnce();
      } finally { storage.close(); }
    },
  );

  it("continues OPFS short writes at the accepted prefix and preserves quota failure", async () => {
    const saved = new Uint8Array(8);
    const positions: number[] = [];
    let constrained = true;
    const access = {
      write(source: Uint8Array, { at }: { at: number }) {
        positions.push(at);
        if (constrained && at === 5) throw new DOMException("quota exhausted", "QuotaExceededError");
        const count = Math.min(2, source.length);
        saved.set(source.subarray(0, count), at);
        return count;
      },
      close() {},
    };
    const file = { createSyncAccessHandle: async () => access } as unknown as FileSystemFileHandle;
    const storage = await OpfsOverlayStorageFile.openHandle(file);
    try {
      const payload = Uint8Array.of(11, 22, 33, 44, 55);
      expect(() => storage.writeAllAt(3, payload)).toThrow(/ENOSPC/);
      expect([...saved]).toEqual([0, 0, 0, 11, 22, 0, 0, 0]);
      constrained = false;
      storage.writeAllAt(3, payload);
      expect(positions).toEqual([3, 5, 3, 5, 7]);
      expect([...saved]).toEqual([0, 0, 0, 11, 22, 33, 44, 55]);
    } finally { storage.close(); }
  });
});
