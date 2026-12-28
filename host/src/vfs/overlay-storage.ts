/// <reference path="./opfs-types.d.ts" />
// Worker OPFS types must be visible through both host entry points. This
// declaration adds no runtime capability; Node uses OverlayStorageFile.
import { hostFilePositionToSafeNumber } from "../file-offset";
import { browserPersistenceDirectory } from "../browser-computer-storage";
import { OPEN_FLAGS } from "../generated/abi";
import type { HostFileOffset, StatResult } from "../types";
import type { DiskDirectory } from "./disk-files";
import type { StorageCloseLedger } from "../storage-close-ledger";

export interface OverlayStorageBackend {
  open(name: string, flags: number, mode: number): number;
  close(handle: number): number;
  fsync(handle: number): void;
  read(handle: number, destination: Uint8Array, position: number, length: number): number;
  write(handle: number, source: Uint8Array, position: number, length: number): number;
  fstat(handle: number): Pick<StatResult, "size" | "nlink">;
  ftruncate(handle: number, length: number): void;
}

export interface PersistentOverlayStorage {
  len(): number;
  readExactAt(offset: HostFileOffset, destination: Uint8Array): void;
  writeAllAt(offset: HostFileOffset, source: Uint8Array): void;
  flush(): void;
  truncate(length: HostFileOffset): void;
  close(): void;
}

export class OverlayStorageUnexpectedEofError extends Error {
  readonly code = "EIO";

  constructor() {
    super("EIO: persistent overlay storage reached unexpected end of file");
  }
}

const MAX_IO_BYTES = 1024 * 1024;

function storageError(code: "EBADF" | "EIO" | "ENOSPC" | "EOVERFLOW"): Error & { code: string } {
  const error = new Error(`${code}: persistent overlay storage`) as Error & { code: string };
  error.code = code;
  return error;
}

function opfsStorageError(error: unknown): unknown {
  // Firefox has an exception of its own, not a DOMException, for a device without space.
  const name = (error as { name?: unknown } | null)?.name;
  return name === "QuotaExceededError" || name === "NS_ERROR_FILE_NO_DEVICE_SPACE" ? storageError("ENOSPC") : error;
}

function checkedPosition(offset: HostFileOffset, length: number): number {
  const position = hostFilePositionToSafeNumber(offset);
  if (!Number.isSafeInteger(length) || length < 0 || !Number.isSafeInteger(position + length)) {
    throw storageError("EOVERFLOW");
  }
  return position;
}

export class OverlayStorageFile implements PersistentOverlayStorage {
  private handle: number | null;
  private closeHandle: () => void;

  private constructor(
    private readonly backend: OverlayStorageBackend,
    handle: number,
  ) {
    this.handle = handle;
    this.closeHandle = () => this.closeNative();
  }

  static open(backend: OverlayStorageBackend, path: string, create = true, requireSingleLink = false, closeLedger?: StorageCloseLedger): OverlayStorageFile {
    const handle = backend.open(
      path,
      OPEN_FLAGS.O_RDWR | (create ? OPEN_FLAGS.O_CREAT : 0) | OPEN_FLAGS.O_NOFOLLOW,
      0o600,
    );
    const storage = new OverlayStorageFile(backend, handle);
    if (closeLedger !== undefined) {
      storage.closeHandle = closeLedger.retain(() => { storage.closeNative(); });
    }
    if (requireSingleLink) {
      try {
        if (backend.fstat(handle).nlink !== 1) {
          throw new Error(`rootfs persistence storage has multiple hard links: ${path}`);
        }
      } catch (error) {
        try { storage.close(); }
        catch (cleanupError) { throw new AggregateError([error, cleanupError], "persistent overlay acquisition cleanup failed"); }
        throw error;
      }
    }
    return storage;
  }

  private liveHandle(): number {
    if (this.handle === null) throw storageError("EBADF");
    return this.handle;
  }

  len(): number {
    const size = this.backend.fstat(this.liveHandle()).size;
    if (!Number.isSafeInteger(size) || size < 0) throw storageError("EOVERFLOW");
    return size;
  }

  readExactAt(offset: HostFileOffset, destination: Uint8Array): void {
    const start = checkedPosition(offset, destination.byteLength);
    const handle = this.liveHandle();
    let done = 0;
    while (done < destination.byteLength) {
      const chunk = destination.subarray(done, done + MAX_IO_BYTES);
      const read = this.backend.read(handle, chunk, start + done, chunk.byteLength);
      if (read === 0) throw new OverlayStorageUnexpectedEofError();
      if (!Number.isInteger(read) || read < 0 || read > chunk.byteLength) {
        throw storageError("EIO");
      }
      done += read;
    }
  }

  writeAllAt(offset: HostFileOffset, source: Uint8Array): void {
    const start = checkedPosition(offset, source.byteLength);
    const handle = this.liveHandle();
    let done = 0;
    while (done < source.byteLength) {
      const chunk = source.subarray(done, done + MAX_IO_BYTES);
      const written = this.backend.write(handle, chunk, start + done, chunk.byteLength);
      if (!Number.isInteger(written) || written <= 0 || written > chunk.byteLength) {
        throw storageError("EIO");
      }
      done += written;
    }
  }

  flush(): void {
    this.backend.fsync(this.liveHandle());
  }

  truncate(length: HostFileOffset): void {
    this.backend.ftruncate(this.liveHandle(), checkedPosition(length, 0));
  }

  close(): void {
    this.closeHandle();
  }

  private closeNative(): void {
    if (this.handle === null) return;
    this.backend.close(this.handle);
    this.handle = null;
  }
}

/** Reads like an image reader: what there is up to the end, then 0. */
export function overlayStorageReader(
  storage: Pick<PersistentOverlayStorage, "len" | "readExactAt">,
): (offset: number, destination: Uint8Array) => number {
  const length = storage.len();
  return (offset, destination) => {
    const bytes = destination.subarray(0, Math.max(0, Math.min(destination.byteLength, length - offset)));
    if (bytes.byteLength > 0) storage.readExactAt(offset, bytes);
    return bytes.byteLength;
  };
}

const DISK_ENTRY = /^(?:activation[01]|g(?:0|[1-9][0-9]*)\.volume(?:-seal|-redo)?)$/;

function opfsDiskFile(name: string, entry: string): string {
  if (!/^[a-zA-Z0-9_-]{1,128}$/.test(name) || !DISK_ENTRY.test(entry)) throw storageError("EIO");
  return `${name}.${entry}`;
}

/** The files of the saved computer `name`. A browser orders name changes itself. */
export function opfsDiskDirectory(name: string, closeLedger?: StorageCloseLedger): DiskDirectory {
  return {
    async *list() {
      const prefix = `${name}.`;
      for await (const filename of (await browserPersistenceDirectory(name)).keys()) {
        if (filename.startsWith(prefix)) yield filename.slice(prefix.length);
      }
    },
    open: (entry, create) => OpfsOverlayStorageFile.openEntry(name, entry, create, closeLedger),
    async remove(entry) {
      const filename = opfsDiskFile(name, entry);
      try {
        await (await browserPersistenceDirectory(name)).removeEntry(filename);
      } catch (error) {
        if (!(error instanceof DOMException && error.name === "NotFoundError")) throw error;
      }
    },
    async hasRoom(file, bytes) {
      // Chromium refuses to make a file longer at its real limit, where its
      // estimate still shows free space. WebKit makes it longer, raises the
      // quota if it can, and shows in the estimate when it cannot. So make the
      // file longer and shorter again, and look at both. The usage is from
      // before: the browser may count the longer file for a while.
      const { usage = 0 } = await navigator.storage.estimate();
      const length = file.len();
      try {
        file.truncate(length + bytes);
      } catch (error) {
        if ((error as { code?: unknown }).code === "ENOSPC") return false;
        throw error;
      } finally {
        file.truncate(length);
      }
      const { quota = Infinity } = await navigator.storage.estimate();
      return quota - usage >= bytes;
    },
  };
}

export class OpfsOverlayStorageFile implements PersistentOverlayStorage {
  private constructor(
    private handle: FileSystemSyncAccessHandle | null,
    private readonly closeHandle: () => void,
  ) {}

  static async openHandle(file: FileSystemFileHandle, closeLedger?: StorageCloseLedger): Promise<OpfsOverlayStorageFile> {
    const handle = await file.createSyncAccessHandle();
    const close = closeLedger?.retain(() => { handle.close(); }) ?? (() => handle.close());
    return new OpfsOverlayStorageFile(handle, close);
  }

  /** `null` when there is no such file and `create` is false. */
  static async openEntry(
    name: string, entry: string, create: boolean, closeLedger?: StorageCloseLedger,
  ): Promise<OpfsOverlayStorageFile | null> {
    const filename = opfsDiskFile(name, entry);
    let stage = "root";
    try {
      stage = "directory";
      const directory = await browserPersistenceDirectory(name);
      stage = "file";
      const file = await directory.getFileHandle(filename, { create });
      stage = "access handle";
      return await OpfsOverlayStorageFile.openHandle(file, closeLedger);
    } catch (error) {
      if (!create && stage === "file" && error instanceof DOMException && error.name === "NotFoundError") return null;
      const known = opfsStorageError(error);
      if (known !== error) throw known;
      throw new Error(`persistent overlay OPFS ${stage}: ${error}`);
    }
  }

  private liveHandle(): FileSystemSyncAccessHandle {
    if (this.handle === null) throw storageError("EBADF");
    return this.handle;
  }

  len(): number {
    const length = this.liveHandle().getSize();
    if (!Number.isSafeInteger(length) || length < 0) throw storageError("EOVERFLOW");
    return length;
  }

  readExactAt(offset: HostFileOffset, destination: Uint8Array): void {
    const start = checkedPosition(offset, destination.byteLength);
    const handle = this.liveHandle();
    let done = 0;
    while (done < destination.byteLength) {
      const chunk = destination.subarray(done, done + MAX_IO_BYTES);
      const read = handle.read(chunk, { at: start + done });
      if (read === 0) throw new OverlayStorageUnexpectedEofError();
      if (!Number.isInteger(read) || read < 0 || read > chunk.byteLength) throw storageError("EIO");
      done += read;
    }
  }

  writeAllAt(offset: HostFileOffset, source: Uint8Array): void {
    const start = checkedPosition(offset, source.byteLength);
    const handle = this.liveHandle();
    let done = 0;
    while (done < source.byteLength) {
      const chunk = source.subarray(done, done + MAX_IO_BYTES);
      let written: number;
      try {
        written = handle.write(chunk, { at: start + done });
      } catch (error) {
        throw opfsStorageError(error);
      }
      if (!Number.isInteger(written) || written <= 0 || written > chunk.byteLength) {
        // [RUNTIME-WORKAROUND: CHROMIUM-OPFS-NO-SPACE-BYTE-COUNT] 2026-11-27:
        // Chromium can return FILE_ERROR_NO_SPACE (-8) as an unsigned count.
        throw storageError(written === 0xffff_fff8 ? "ENOSPC" : "EIO");
      }
      done += written;
    }
  }

  flush(): void {
    try {
      this.liveHandle().flush();
    } catch (error) {
      throw opfsStorageError(error);
    }
  }
  truncate(length: HostFileOffset): void {
    try {
      this.liveHandle().truncate(checkedPosition(length, 0));
    } catch (error) {
      throw opfsStorageError(error);
    }
  }
  close(): void {
    this.liveHandle();
    this.closeHandle();
    this.handle = null;
  }
}
