import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { OpfsImageIntegrity } from "./opfs-image-reader";
import { isOpfsImageIntegrity } from "./image-integrity";
import { memoryResolvedStore, type ResolvedStore } from "./resolved-store";

const CHUNK_BYTES = 1024 * 1024;

export interface StagedRootfsImageProgress {
  phase: "writing" | "flushing" | "verifying";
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

export function isStagedRootfsImageIntegrity(value: unknown): value is OpfsImageIntegrity {
  return isOpfsImageIntegrity(value) && value.chunkBytes === CHUNK_BYTES;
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

/** Compute the transport identity of a flushed, exclusively held candidate. */
export function hashStagedRootfsImage(
  storage: StagedRootfsImageStorage,
  length: number,
  onProgress?: (progress: StagedRootfsImageProgress) => void,
): OpfsImageIntegrity {
  const chunks = hashChunks(storage, length, onProgress);
  let step = chunks.next();
  while (!step.done) step = chunks.next();
  return step.value;
}

/** {@link hashStagedRootfsImage} that lets the worker run programs in between. */
export async function hashStagedRootfsImageAsync(
  storage: StagedRootfsImageStorage,
  length: number,
  onProgress?: (progress: StagedRootfsImageProgress) => void,
): Promise<OpfsImageIntegrity> {
  const chunks = hashChunks(storage, length, onProgress);
  let step = chunks.next();
  while (!step.done) {
    await new Promise<void>(resolve => setTimeout(resolve, 0));
    step = chunks.next();
  }
  return step.value;
}

function* hashChunks(
  storage: StagedRootfsImageStorage,
  length: number,
  onProgress?: (progress: StagedRootfsImageProgress) => void,
): Generator<void, OpfsImageIntegrity> {
  if (!Number.isSafeInteger(length) || length <= 0) throw new Error("invalid staged rootfs length");
  if (storage.getSize() !== length) {
    throw new Error("rootfs export staging file has an invalid length");
  }
  const buffer = new Uint8Array(CHUNK_BYTES);
  const imageHash = sha256.create();
  const verificationReportStep = Math.max(CHUNK_BYTES, Math.ceil(length / 100));
  let verifiedReported = 0;
  onProgress?.({ phase: "verifying", completed: 0, total: length });
  yield;
  for (let offset = 0; offset < length; offset += CHUNK_BYTES) {
    const count = Math.min(CHUNK_BYTES, length - offset);
    const chunk = buffer.subarray(0, count);
    storage.readExactAt(offset, chunk);
    imageHash.update(chunk);
    const verified = offset + count;
    if (verified < length && verified - verifiedReported >= verificationReportStep) {
      onProgress?.({ phase: "verifying", completed: verified, total: length });
      verifiedReported = verified;
    }
    if (verified < length && verified % (8 * CHUNK_BYTES) === 0) yield;
  }
  const imageSha256 = bytesToHex(imageHash.digest());
  onProgress?.({ phase: "verifying", completed: length, total: length });
  return { length, chunkBytes: CHUNK_BYTES, imageSha256 };
}
