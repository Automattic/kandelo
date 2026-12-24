import { Decompress } from "fzstd";
import { sha256 } from "@noble/hashes/sha2.js";
import { loadPositionedImageWriterModuleBytes } from "../../../lib/kernel-owned-boot";
import { stageSourceImageFile, UnprovenImageCodecCleanupError } from "./persistent-image-codec";
import type { ImageCodecOptions } from "./persistent-image-codec";
import type { OpfsImageIntegrity } from "../../../../../host/src/vfs/opfs-image-reader";
import { identityEncodedContentLength } from "../../../../../web-libs/kandelo-session/src/sized-download";
import type { ImageDecompressionProgress } from "../../../../../web-libs/kandelo-session/src/kernel-host";
import { referenceOpfsFile, type OpfsFileReference } from "../../../../../host/src/vfs/opfs-file-reference";

const CHUNK_BYTES = 1024 * 1024;
export const MAX_STAGED_VFS_IMAGE_BYTES = 64 * 1024 * 1024 * 1024;
const MAX_ZSTD_WINDOW_BYTES = 16 * 1024 * 1024;
const MAX_ZSTD_BLOCK_BYTES = 128 * 1024;
const ZSTD_MAGIC = [0x28, 0xb5, 0x2f, 0xfd];
const SOURCE_FILE_PATTERN = /^source-[0-9a-f-]{36}\.vfs$/;
let sourceStagingQuarantined = false;

function assertSourceStagingAvailable(): void {
  if (sourceStagingQuarantined) throw sourceQuarantineError();
}

function sourceQuarantineError(): UnprovenImageCodecCleanupError {
  const error = new UnprovenImageCodecCleanupError(new Error("Source staging ownership is quarantined until page close"));
  error.message = "Source staging ownership is quarantined until page close";
  return error;
}

function sourceLockName(name: string): string {
  return `kandelo-persistent-source-${name}`;
}

async function reclaimAbandonedSources(directory: FileSystemDirectoryHandle): Promise<void> {
  if (!navigator.locks) throw new Error("persistent VFS source staging requires Web Locks");
  for await (const name of directory.keys()) {
    if (!SOURCE_FILE_PATTERN.test(name)) continue;
    await navigator.locks.request(sourceLockName(name), { ifAvailable: true }, async (lock) => {
      if (lock !== null) await directory.removeEntry(name).catch((error: unknown) => {
        // A document's Web Locks can end while its old worker still has an
        // OPFS handle open. Leave that file for a later sweep.
        if (error instanceof DOMException && error.name === "NoModificationAllowedError") {
          console.warn("Source image is still in use; deferring abandoned-file cleanup", name);
          return;
        }
        if (!(error instanceof DOMException && error.name === "NotFoundError")) throw error;
      });
    });
  }
}

async function holdSourceLock(name: string): Promise<() => Promise<void>> {
  if (!navigator.locks) throw new Error("persistent VFS source staging requires Web Locks");
  let signalRelease!: () => void;
  const released = new Promise<void>((resolve) => { signalRelease = resolve; });
  let signalAcquired!: () => void;
  let signalFailed!: (error: unknown) => void;
  const acquired = new Promise<void>((resolve, reject) => {
    signalAcquired = resolve;
    signalFailed = reject;
  });
  const holding = navigator.locks.request(sourceLockName(name), async () => {
    signalAcquired();
    await released;
  });
  void holding.catch(signalFailed);
  await acquired;
  return async () => {
    signalRelease();
    await holding;
  };
}

class StreamBytes {
  private current: Uint8Array<ArrayBufferLike> = new Uint8Array();
  private offset = 0;
  private readonly pending: Uint8Array[];
  private received: number;

  constructor(
    prefix: Uint8Array[],
    private readonly readSource: () => Promise<ReadableStreamReadResult<Uint8Array>>,
    private readonly onProgress: (loadedBytes: number, totalBytes: number | undefined) => void,
    private readonly totalBytes: number | undefined,
  ) {
    this.pending = [...prefix];
    this.received = prefix.reduce((total, chunk) => total + chunk.byteLength, 0);
  }

  async take(count: number, label: string, allowEnd = false): Promise<Uint8Array | null> {
    const bytes = new Uint8Array(count);
    let copied = 0;
    while (copied < count) {
      if (this.offset === this.current.byteLength) {
        const pending = this.pending.shift();
        if (pending !== undefined) {
          this.current = pending;
        } else {
          const next = await this.readSource();
          if (next.done) {
            if (allowEnd && copied === 0) return null;
            throw new Error(`zstd VFS image has a truncated ${label}`);
          }
          this.current = next.value;
          this.received += next.value.byteLength;
          this.onProgress(this.received, this.totalBytes);
        }
        this.offset = 0;
        if (this.current.byteLength === 0) continue;
      }
      const available = Math.min(count - copied, this.current.byteLength - this.offset);
      bytes.set(this.current.subarray(this.offset, this.offset + available), copied);
      this.offset += available;
      copied += available;
    }
    return bytes;
  }

  async skip(count: number): Promise<void> {
    while (count > 0) {
      const step = Math.min(count, CHUNK_BYTES);
      await this.take(step, "skippable frame");
      count -= step;
    }
  }
}

async function* decodeZstdToSource(
  prefix: Uint8Array[],
  readSource: () => Promise<ReadableStreamReadResult<Uint8Array>>,
  onProgress: (loadedBytes: number, totalBytes: number | undefined) => void,
  totalBytes: number | undefined,
): AsyncGenerator<Uint8Array> {
  const input = new StreamBytes(prefix, readSource, onProgress, totalBytes);
  const outputs: Uint8Array[] = [];
  const decompressor = new Decompress((bytes) => {
    if (bytes.byteLength > 0) outputs.push(bytes);
  });
  let frames = 0;
  let declaredTotal = 0;
  const take = async (count: number, label: string) => (await input.take(count, label))!;
  const decode = function* (bytes: Uint8Array) {
    decompressor.push(bytes);
    yield* outputs;
    outputs.length = 0;
  };
  for (;;) {
    const magicBytes = await input.take(4, "frame magic", true);
    if (magicBytes === null) break;
    const magic = new DataView(magicBytes.buffer).getUint32(0, true);
    if (magic >= 0x184d2a50 && magic <= 0x184d2a5f) {
      const sizeBytes = await take(4, "skippable frame size");
      await input.skip(new DataView(sizeBytes.buffer).getUint32(0, true));
      continue;
    }
    if (magic !== 0xfd2fb528) throw new Error("zstd VFS image contains an invalid frame magic");
    frames++;
    const descriptorBytes = await take(1, "frame descriptor");
    const descriptor = descriptorBytes[0]!;
    if ((descriptor & 0x08) !== 0) throw new Error("zstd VFS image uses a reserved frame descriptor bit");
    const singleSegment = (descriptor & 0x20) !== 0;
    const windowDescriptorBytes = singleSegment ? new Uint8Array() : await take(1, "window descriptor");
    const dictionaryBytes = await take([0, 1, 2, 4][descriptor & 0x03]!, "dictionary identity");
    const contentSizeFlag = descriptor >>> 6;
    const contentSizeBytes = await take(contentSizeFlag === 0 ? (singleSegment ? 1 : 0) : 1 << contentSizeFlag, "frame header");
    let contentSize: bigint | undefined;
    if (contentSizeBytes.byteLength > 0) {
      contentSize = 0n;
      for (let index = 0; index < contentSizeBytes.byteLength; index++) {
        contentSize |= BigInt(contentSizeBytes[index]!) << BigInt(index * 8);
      }
      if (contentSizeFlag === 1) contentSize += 256n;
    }
    let windowSize = contentSize;
    if (!singleSegment) {
      const descriptorValue = windowDescriptorBytes[0]!;
      const base = 1n << BigInt(10 + (descriptorValue >>> 3));
      windowSize = base + (base >> 3n) * BigInt(descriptorValue & 7);
    }
    if (windowSize !== undefined && windowSize > BigInt(MAX_ZSTD_WINDOW_BYTES)) {
      throw new Error("zstd VFS image exceeds its streaming window bound");
    }
    if (contentSize !== undefined && contentSize > BigInt(MAX_STAGED_VFS_IMAGE_BYTES - declaredTotal)) {
      throw new Error("zstd VFS image exceeds its decompressed byte bound");
    }
    const frameHeader = new Uint8Array(5 + windowDescriptorBytes.byteLength + dictionaryBytes.byteLength + contentSizeBytes.byteLength);
    frameHeader.set(magicBytes);
    frameHeader.set(descriptorBytes, 4);
    frameHeader.set(windowDescriptorBytes, 5);
    frameHeader.set(dictionaryBytes, 5 + windowDescriptorBytes.byteLength);
    frameHeader.set(contentSizeBytes, 5 + windowDescriptorBytes.byteLength + dictionaryBytes.byteLength);
    yield* decode(frameHeader);
    let frameBound = 0;
    for (;;) {
      const blockHeader = await take(3, "block header");
      const header = blockHeader[0]! | (blockHeader[1]! << 8) | (blockHeader[2]! << 16);
      const last = (header & 1) !== 0;
      const blockType = (header >>> 1) & 3;
      const blockSize = header >>> 3;
      if (blockType === 3 || blockSize > MAX_ZSTD_BLOCK_BYTES) {
        throw new Error("zstd VFS image contains an invalid block header");
      }
      frameBound += blockType === 2 ? MAX_ZSTD_BLOCK_BYTES : blockSize;
      if (contentSize === undefined && frameBound > MAX_STAGED_VFS_IMAGE_BYTES - declaredTotal) {
        throw new Error("zstd VFS image exceeds its decompressed byte bound");
      }
      const payload = await take(blockType === 1 ? 1 : blockSize, "block payload");
      const block = new Uint8Array(3 + payload.byteLength);
      block.set(blockHeader);
      block.set(payload, 3);
      yield* decode(block);
      if (last) break;
    }
    if ((descriptor & 0x04) !== 0) yield* decode(await take(4, "content checksum"));
    if (contentSize !== undefined && contentSize > BigInt(frameBound)) {
      throw new Error("zstd VFS image frame content exceeds its block bound");
    }
    declaredTotal += contentSize === undefined ? frameBound : Number(contentSize);
  }
  if (frames === 0) throw new Error("zstd VFS image contains no data frame");
  decompressor.push(new Uint8Array(), true);
  yield* outputs;
}

export interface StagedSourceImage {
  file: FileSystemFileHandle;
  reference: OpfsFileReference;
  integrity: OpfsImageIntegrity;
  remove(): Promise<void>;
  /**
   * Give the file a place and a name of its own, without copying it, and end
   * this source. False means that this browser cannot, and changes nothing.
   */
  moveTo(directory: FileSystemDirectoryHandle, name: string): Promise<boolean>;
  retain(): void;
}

export interface VfsSourceIdentity {
  bytes: number;
  sha256: string;
}

export async function stageRawVfsSourceImage(
  response: Response,
  onProgress: (loadedBytes: number, totalBytes: number | undefined) => void,
  stagingDirectory?: FileSystemDirectoryHandle,
  sourceIdentity?: VfsSourceIdentity,
  onDecompressionProgress?: (progress: ImageDecompressionProgress) => void,
  options: ImageCodecOptions = {},
): Promise<StagedSourceImage> {
  assertSourceStagingAvailable();
  if (sourceIdentity !== undefined && (
    !Number.isSafeInteger(sourceIdentity.bytes) || sourceIdentity.bytes < 1 ||
    sourceIdentity.bytes > MAX_STAGED_VFS_IMAGE_BYTES ||
    !/^[0-9a-f]{64}$/.test(sourceIdentity.sha256)
  )) {
    throw new Error("VFS source identity is invalid");
  }
  if (response.body === null) throw new Error("VFS image has no response body");
  const reader = response.body.getReader();
  const totalBytes = identityEncodedContentLength(response);
  const sourceDigest = sourceIdentity === undefined ? null : sha256.create();
  let sourceLength = 0;
  let producerWindow: Uint8Array<ArrayBufferLike> | undefined;
  let producerOffset = 0;
  const readSource = async () => {
    for (;;) {
      if (producerWindow === undefined || producerOffset === producerWindow.length) {
        producerWindow = undefined;
        const next = await reader.read();
        if (next.done) return next;
        const length = next.value.byteLength;
        if (length > MAX_STAGED_VFS_IMAGE_BYTES - sourceLength) throw new Error("VFS source exceeds its staged byte bound");
        if (sourceIdentity !== undefined && length > sourceIdentity.bytes - sourceLength) {
          throw new Error("VFS source exceeds its authenticated byte length");
        }
        producerWindow = new Uint8Array(next.value.buffer, next.value.byteOffset, length);
        producerOffset = 0;
        if (length === 0) continue;
      }
      const count = Math.min(65536, producerWindow.length - producerOffset);
      const bytes = new Uint8Array(new Uint8Array(producerWindow.buffer, producerWindow.byteOffset + producerOffset, count));
      producerOffset += count;
      if (producerOffset === producerWindow.length) producerWindow = undefined;
      sourceLength += count;
      sourceDigest?.update(bytes);
      return { done: false as const, value: bytes };
    }
  };
  const prefix: Uint8Array[] = [];
  let prefixLength = 0;
  try {
    if (totalBytes !== undefined && totalBytes > MAX_STAGED_VFS_IMAGE_BYTES) {
      throw new Error("VFS source exceeds its staged byte bound");
    }
    if (sourceIdentity !== undefined && totalBytes !== undefined && totalBytes !== sourceIdentity.bytes) {
      throw new Error("VFS source content-length differs from its authenticated byte length");
    }
    while (prefixLength < 4) {
      const next = await readSource();
      if (next.done) break;
      prefix.push(next.value);
      prefixLength += next.value.byteLength;
      onProgress(prefixLength, totalBytes);
    }
    const header = new Uint8Array(Math.min(4, prefixLength));
    let copied = 0;
    for (const bytes of prefix) {
      const count = Math.min(bytes.byteLength, header.byteLength - copied);
      header.set(bytes.subarray(0, count), copied);
      copied += count;
      if (copied === header.byteLength) break;
    }
    const compressed = ZSTD_MAGIC.every((byte, index) => header[index] === byte);

    assertSourceStagingAvailable();
    let directory = stagingDirectory;
    if (directory === undefined) {
      const root = await navigator.storage.getDirectory();
      assertSourceStagingAvailable();
      directory = await root.getDirectoryHandle("kandelo-persistent-overlay", { create: true });
    }
    assertSourceStagingAvailable();
    await reclaimAbandonedSources(directory);
    assertSourceStagingAvailable();
    const name = `source-${crypto.randomUUID()}.vfs`;
    const release = await holdSourceLock(name);
    let file: FileSystemFileHandle;
    try {
      assertSourceStagingAvailable();
      file = await directory.getFileHandle(name, { create: true });
    } catch (error) {
      await release();
      throw error;
    }
    let retained = false;
    let stagingDispatched = false;
    let gone = false;
    const remove = async () => {
      if (gone) return;
      if (retained) throw sourceQuarantineError();
      // Failed deletion does not retire this source's ownership.
      await directory.removeEntry(name);
      gone = true;
      await release();
    };
    const moveTo = async (target: FileSystemDirectoryHandle, targetName: string) => {
      if (retained) throw sourceQuarantineError();
      // Not in TypeScript's DOM types; every supported engine has it for OPFS.
      const movable = file as FileSystemFileHandle & {
        move?(directory: FileSystemDirectoryHandle, name: string): Promise<void>;
      };
      if (typeof movable.move !== "function") return false;
      await movable.move(target, targetName);
      gone = true;
      await release();
      return true;
    };
    try {
      assertSourceStagingAvailable();
      let length = 0;
      const rawChunks = async function* () {
        yield* prefix;
        for (;;) {
          const next = await readSource();
          if (next.done) return;
          yield next.value;
          onProgress(sourceLength, totalBytes);
        }
      };
      const chunks = async function* () {
        if (compressed) onDecompressionProgress?.({ completed: 0, status: "loading" });
        const decoded = compressed ? decodeZstdToSource(prefix, readSource, onProgress, totalBytes) : rawChunks();
        for await (const bytes of decoded) {
          for (let offset = 0; offset < bytes.byteLength; offset += 65536) {
            const part = bytes.subarray(offset, Math.min(bytes.byteLength, offset + 65536));
            if (part.length > MAX_STAGED_VFS_IMAGE_BYTES - length) throw new Error("VFS image exceeds its decompressed byte bound");
            length += part.length;
            yield part;
          }
          if (compressed) onDecompressionProgress?.({ completed: length, status: "loading" });
        }
        if (sourceIdentity !== undefined) {
          if (sourceLength !== sourceIdentity.bytes) throw new Error("VFS source differs from its authenticated byte length");
          const actualSha256 = Array.from(sourceDigest!.digest(), byte => byte.toString(16).padStart(2, "0")).join("");
          if (actualSha256 !== sourceIdentity.sha256) {
            throw new Error("VFS source SHA-256 differs from its authenticated digest");
          }
        }
      };
      const moduleBytes = await loadPositionedImageWriterModuleBytes();
      assertSourceStagingAvailable();
      stagingDispatched = true;
      const staged = await stageSourceImageFile(file, moduleBytes, MAX_STAGED_VFS_IMAGE_BYTES, chunks(), {
        ...options, assertCurrent: () => { assertSourceStagingAvailable(); options.assertCurrent?.(); },
      });
      if (staged.length !== length) throw new Error("Source staging worker returned a different byte length");
      onProgress(sourceLength, sourceLength);
      if (compressed) onDecompressionProgress?.({ completed: length, total: length, status: "complete" });
      return { file, reference: await referenceOpfsFile(file), integrity: { length, chunkBytes: CHUNK_BYTES, imageSha256: staged.imageSha256 }, remove, moveTo,
        retain: () => { retained = true; sourceStagingQuarantined = true; } };
    } catch (error) {
      if (stagingDispatched && error instanceof UnprovenImageCodecCleanupError) { retained = true; sourceStagingQuarantined = true; }
      else await remove().catch(() => {});
      throw error;
    }
  } catch (error) {
    await reader.cancel().catch(() => {});
    throw error;
  } finally {
    reader.releaseLock();
  }
}
