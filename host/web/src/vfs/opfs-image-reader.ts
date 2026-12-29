import type { StorageCloseLedger } from "../../../src/storage-close-ledger";
import { MAX_IMAGE_READ_BYTES } from "../../../src/vfs/image-integrity";

interface PositionedOpfsHandle {
  getSize(): number;
  read(destination: Uint8Array, options: { at: number }): number;
  close(): void;
}

type ReadOnlyOpfsFile = FileSystemFileHandle & {
  createSyncAccessHandle(options: { mode: "read-only" }): Promise<PositionedOpfsHandle>;
};

/** An image in browser storage that the kernel reads, checks and caches. */
export class OpfsImageReader {
  private reportedReadFailure = false;
  /** The browser does not read into memory that Workers share. */
  private scratch: Uint8Array | null = new Uint8Array(MAX_IMAGE_READ_BYTES);

  private constructor(
    private readonly handle: PositionedOpfsHandle,
    readonly length: number,
    private readonly closeHandle: () => void,
  ) {}

  static async open(file: FileSystemFileHandle, closeLedger?: StorageCloseLedger): Promise<OpfsImageReader> {
    const handle = await (file as ReadOnlyOpfsFile).createSyncAccessHandle({ mode: "read-only" });
    const close = closeLedger?.retain(() => { handle.close(); }) ?? (() => handle.close());
    try {
      const length = handle.getSize();
      if (!Number.isSafeInteger(length) || length <= 0) {
        throw new Error("OPFS rootfs image has an invalid length");
      }
      return new OpfsImageReader(handle, length, close);
    } catch (error) {
      try {
        close();
      } catch (cleanupFailure) {
        throw new AggregateError([error, cleanupFailure], "OPFS image validation and cleanup failed");
      }
      throw error;
    }
  }

  readAt(offset: number, destination: Uint8Array): number {
    if (!Number.isSafeInteger(offset) || offset < 0) return -22;
    if (offset >= this.length) return 0;
    if (this.scratch === null) return -5;
    try {
      const bytes = this.scratch.subarray(0, Math.min(destination.byteLength, this.length - offset));
      if (bytes.byteLength === 0) return 0;
      const count = this.handle.read(bytes, { at: offset });
      if (!Number.isInteger(count) || count <= 0 || count > bytes.byteLength) {
        throw new Error("incomplete OPFS image read");
      }
      destination.set(bytes.subarray(0, count));
      return count;
    } catch (error) {
      if (!this.reportedReadFailure) {
        this.reportedReadFailure = true;
        try {
          console.warn(`[OpfsImageReader] read failed at byte ${offset} for ${destination.byteLength} bytes: ${String(error).slice(0, 2000)}`);
        } catch {}
      }
      return -5;
    }
  }

  close(): void {
    this.scratch = null;
    this.closeHandle();
  }
}
