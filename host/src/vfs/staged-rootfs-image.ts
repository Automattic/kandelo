import { memoryResolvedStore, type ResolvedStore } from "./resolved-store";

const CHUNK_BYTES = 1024 * 1024;

export interface StagedRootfsImageProgress {
  phase: "writing" | "flushing" | "hashing";
  completed: number;
  total?: number;
}

export interface StagedRootfsImageStorage {
  writeAllAt(offset: number, bytes: Uint8Array): void;
  readExactAt(offset: number, bytes: Uint8Array): void;
  setSize(length: number): void;
  flush(): void;
  getSize(): number;
}

export interface TemporaryImageStorage extends ResolvedStore {
  getSize(): number;
  setSize(length: number): void;
  flush(): void;
}

/** Holds an image in this worker's memory. An unsaved computer fits there. */
export function memoryImageStorage(): TemporaryImageStorage {
  const store = memoryResolvedStore();
  let length = 0;
  return {
    readAt: (offset, destination) =>
      store.readAt(offset, destination.subarray(0, Math.max(0, length - offset))),
    writeAt(offset, source) {
      const count = store.writeAt(offset, source);
      length = Math.max(length, offset + count);
      return count;
    },
    getSize: () => length,
    setSize(size) {
      if (size < length) throw new Error("An image in memory only grows");
      // The store fills what nobody wrote with zeros, up to its end.
      if (size > length) store.writeAt(size - 1, Uint8Array.of(0));
      length = size;
    },
    flush() {},
    close: () => store.close(),
  };
}

/** For the byte-returning export API: write an image, then allocate the result once. */
export async function materializeTemporaryImage(
  file: TemporaryImageStorage,
  write: (storage: StagedRootfsImageStorage) => number,
): Promise<Uint8Array<ArrayBuffer>> {
  const transfer = (operation: "readAt" | "writeAt", offset: number, bytes: Uint8Array) => {
    for (let done = 0; done < bytes.byteLength;) {
      const chunk = bytes.subarray(done, done + CHUNK_BYTES);
      const count = file[operation](offset + done, chunk);
      if (!Number.isInteger(count) || count <= 0 || count > chunk.byteLength) {
        throw new Error(`Temporary rootfs image ${operation} returned an invalid count`);
      }
      done += count;
    }
  };
  try {
    const length = write({
      readExactAt: (offset, bytes) => transfer("readAt", offset, bytes),
      writeAllAt: (offset, bytes) => transfer("writeAt", offset, bytes),
      getSize: () => file.getSize(), setSize: length => file.setSize(length), flush: () => file.flush(),
    });
    let bytes: Uint8Array<ArrayBuffer>;
    try { bytes = new Uint8Array(length); }
    catch (error) {
      if (!(error instanceof RangeError)) throw error;
      throw Object.assign(new Error("Insufficient memory to return the rootfs snapshot", { cause: error }), { code: "ENOMEM" });
    }
    transfer("readAt", 0, bytes);
    return bytes;
  } finally {
    await file.close();
  }
}

/** Report how much of an image has been written, seldom enough to post each report. */
export function reportImageWrites(
  storage: StagedRootfsImageStorage,
  onProgress: (progress: StagedRootfsImageProgress) => void,
): StagedRootfsImageStorage {
  let written = 0;
  let nextReport = CHUNK_BYTES;
  onProgress({ phase: "writing", completed: 0 });
  return {
    readExactAt: (offset, bytes) => storage.readExactAt(offset, bytes),
    writeAllAt(offset, bytes) {
      storage.writeAllAt(offset, bytes);
      written += bytes.byteLength;
      if (written < nextReport) return;
      onProgress({ phase: "writing", completed: written });
      nextReport = written + Math.max(CHUNK_BYTES, Math.floor(written / 4));
    },
    setSize: length => storage.setSize(length),
    flush() {
      onProgress({ phase: "flushing", completed: 0 });
      storage.flush();
    },
    getSize: () => storage.getSize(),
  };
}

/** Report the kernel's one pass over an image it hashes, at most a hundred times. */
export function reportImageHashing(
  storage: StagedRootfsImageStorage,
  onProgress: (progress: StagedRootfsImageProgress) => void,
): StagedRootfsImageStorage {
  const total = storage.getSize();
  const step = Math.max(CHUNK_BYTES, Math.ceil(total / 100));
  let nextReport = step;
  onProgress({ phase: "hashing", completed: 0, total });
  return {
    writeAllAt: (offset, bytes) => storage.writeAllAt(offset, bytes),
    setSize: length => storage.setSize(length),
    flush: () => storage.flush(),
    getSize: () => storage.getSize(),
    readExactAt(offset, bytes) {
      storage.readExactAt(offset, bytes);
      const completed = offset + bytes.byteLength;
      if (completed < nextReport && completed !== total) return;
      onProgress({ phase: "hashing", completed, total });
      nextReport = completed + step;
    },
  };
}
