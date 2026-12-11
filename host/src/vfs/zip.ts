/**
 * Zip central directory parser and entry extractor.
 *
 * Parses zip file metadata from the central directory without
 * decompressing the entire archive. Used by lazy archive registration
 * to index file entries from range-request-fetched bytes.
 */

import { Inflate, inflateSync } from "fflate";
import { FILE_MODES } from "../generated/abi";
import { decompressZipZstd } from "./vfs-image-transport";
import {
  fetchByteRange,
  isStrongEntityTag,
} from "../networking/byte-range-fetch";

// --- Zip format signatures ---

const EOCD_SIGNATURE = 0x06054b50;
const CENTRAL_DIR_SIGNATURE = 0x02014b50;
const LOCAL_FILE_HEADER_SIGNATURE = 0x04034b50;

// Maximum size to search backwards for EOCD (64KiB comment + 22 bytes header)
const EOCD_MAX_SEARCH = 65557;

// Fixed header sizes
const EOCD_MIN_SIZE = 22;
const CENTRAL_DIR_FIXED_SIZE = 46;
const LOCAL_HEADER_FIXED_SIZE = 30;

// Compression methods
const COMPRESSION_STORE = 0;
const COMPRESSION_DEFLATE = 8;
const COMPRESSION_ZSTD = 93;

// Unix creator OS code
const CREATOR_UNIX = 3;

const { S_IFLNK, S_IFMT } = FILE_MODES;
const fileNameDecoder = new TextDecoder("utf-8", {
  fatal: true,
  ignoreBOM: true,
});
const textEncoder = new TextEncoder();

export interface ZipEntry {
  fileName: string;
  /** Exact filename bytes from the central directory. */
  fileNameBytes: Uint8Array;
  compressedSize: number;
  uncompressedSize: number;
  compressionMethod: number;
  localHeaderOffset: number;
  mode: number;
  isDirectory: boolean;
  isSymlink: boolean;
  externalAttrs: number;
  creatorOS: number;
}

/**
 * Find the End of Central Directory record by searching backwards
 * from the end of the data.
 */
function findEOCD(data: Uint8Array): number {
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  const searchStart = Math.max(0, data.length - EOCD_MAX_SEARCH);

  for (let i = data.length - EOCD_MIN_SIZE; i >= searchStart; i--) {
    if (view.getUint32(i, true) === EOCD_SIGNATURE) {
      return i;
    }
  }
  throw new Error("Zip EOCD record not found");
}

/**
 * Parse the central directory from zip file bytes and return all entries.
 */
export function parseZipCentralDirectory(data: Uint8Array): ZipEntry[] {
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);

  // Find and parse EOCD
  const eocdOffset = findEOCD(data);
  const cdEntryCount = view.getUint16(eocdOffset + 10, true);
  const cdOffset = view.getUint32(eocdOffset + 16, true);

  const entries: ZipEntry[] = [];
  let offset = cdOffset;

  for (let i = 0; i < cdEntryCount; i++) {
    if (view.getUint32(offset, true) !== CENTRAL_DIR_SIGNATURE) {
      throw new Error(
        `Invalid central directory entry signature at offset ${offset}`,
      );
    }

    const versionMadeBy = view.getUint16(offset + 4, true);
    const compressionMethod = view.getUint16(offset + 10, true);
    const compressedSize = view.getUint32(offset + 20, true);
    const uncompressedSize = view.getUint32(offset + 24, true);
    const fileNameLength = view.getUint16(offset + 28, true);
    const extraFieldLength = view.getUint16(offset + 30, true);
    const commentLength = view.getUint16(offset + 32, true);
    const externalAttrs = view.getUint32(offset + 38, true);
    const localHeaderOffset = view.getUint32(offset + 42, true);

    // Copy the member name so a parsed entry does not retain the entire ZIP
    // backing buffer merely to expose its original bytes.
    const fileNameBytes = new Uint8Array(
      data.subarray(
        offset + CENTRAL_DIR_FIXED_SIZE,
        offset + CENTRAL_DIR_FIXED_SIZE + fileNameLength,
      ),
    );
    let fileName: string;
    try {
      fileName = fileNameDecoder.decode(fileNameBytes);
    } catch {
      throw new Error(
        `Invalid UTF-8 in ZIP member name at central directory offset ${offset}`,
      );
    }
    if (!bytesEqual(fileNameBytes, textEncoder.encode(fileName))) {
      throw new Error(
        `ZIP member name at central directory offset ${offset} cannot be preserved byte-for-byte`,
      );
    }

    const creatorOS = versionMadeBy >> 8;

    // Extract Unix permissions from external attributes
    let mode: number;
    if (creatorOS === CREATOR_UNIX) {
      const unixMode = (externalAttrs >> 16) & 0xffff;
      mode = unixMode;
    } else {
      // Default permissions when Unix mode is absent
      if (
        fileName.startsWith("bin/") ||
        fileName.startsWith("sbin/") ||
        fileName.includes("/bin/") ||
        fileName.includes("/sbin/")
      ) {
        mode = 0o755;
      } else {
        mode = 0o644;
      }
    }

    const isDirectory = fileName.endsWith("/");
    const isSymlink = creatorOS === CREATOR_UNIX && (mode & S_IFMT) === S_IFLNK;

    entries.push({
      fileName,
      fileNameBytes,
      compressedSize,
      uncompressedSize,
      compressionMethod,
      localHeaderOffset,
      mode,
      isDirectory,
      isSymlink,
      externalAttrs,
      creatorOS,
    });

    // Advance to next central directory entry
    offset +=
      CENTRAL_DIR_FIXED_SIZE + fileNameLength + extraFieldLength + commentLength;
  }

  return entries;
}

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

/**
 * Extract and decompress a single file from zip bytes given its central
 * directory entry. Supports stored, Deflate, and Zstandard members.
 */
export function extractZipEntry(data: Uint8Array, entry: ZipEntry): Uint8Array {
  if (entry.compressionMethod === COMPRESSION_ZSTD) {
    return extractZipEntryBounded(data, entry, entry.uncompressedSize);
  }
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);

  // Read local file header to get actual variable-length field sizes
  const localOffset = entry.localHeaderOffset;
  if (view.getUint32(localOffset, true) !== LOCAL_FILE_HEADER_SIGNATURE) {
    throw new Error(
      `Invalid local file header signature at offset ${localOffset}`,
    );
  }

  const localFileNameLength = view.getUint16(localOffset + 26, true);
  const localExtraLength = view.getUint16(localOffset + 28, true);

  const dataStart =
    localOffset + LOCAL_HEADER_FIXED_SIZE + localFileNameLength + localExtraLength;
  const compressedData = data.subarray(
    dataStart,
    dataStart + entry.compressedSize,
  );

  if (entry.compressionMethod === COMPRESSION_STORE) {
    // Stored — no compression, return raw bytes
    return new Uint8Array(compressedData);
  } else if (entry.compressionMethod === COMPRESSION_DEFLATE) {
    // Deflate — decompress using fflate
    return inflateSync(compressedData);
  } else {
    throw new Error(
      `Unsupported compression method: ${entry.compressionMethod}`,
    );
  }
}

/**
 * Extract one ZIP member into an exact caller-declared bound.
 *
 * Deferred-tree descriptors are untrusted and must not let a forged central
 * directory turn a small inventory size into an unbounded DEFLATE allocation.
 * The streaming inflater rejects output beyond `expectedSize` and also rejects
 * a short stream. Existing legacy callers retain extractZipEntry().
 */
export function extractZipEntryBounded(
  data: Uint8Array,
  entry: ZipEntry,
  expectedSize: number,
): Uint8Array {
  if (!Number.isSafeInteger(expectedSize) || expectedSize < 0) {
    throw new Error("Invalid bounded ZIP member size");
  }
  if (entry.uncompressedSize !== expectedSize) {
    throw new Error(
      `ZIP member ${entry.fileName} declares ${entry.uncompressedSize} bytes, ` +
        `expected ${expectedSize}`,
    );
  }
  const compressedData = zipCompressedData(data, entry);
  if (entry.compressionMethod === COMPRESSION_STORE) {
    if (compressedData.byteLength !== expectedSize) {
      throw new Error(`Stored ZIP member ${entry.fileName} has an invalid size`);
    }
    return new Uint8Array(compressedData);
  }
  if (entry.compressionMethod === COMPRESSION_ZSTD) {
    return decompressZipZstd(compressedData, expectedSize);
  }
  if (entry.compressionMethod !== COMPRESSION_DEFLATE) {
    throw new Error(`Unsupported compression method: ${entry.compressionMethod}`);
  }

  const output = new Uint8Array(expectedSize);
  let total = 0;
  const inflater = new Inflate((chunk) => {
    if (chunk.byteLength > expectedSize - total) {
      throw new Error(
        `ZIP member ${entry.fileName} expands beyond ${expectedSize} bytes`,
      );
    }
    output.set(chunk, total);
    total += chunk.byteLength;
  });
  inflater.push(compressedData, true);
  if (total !== expectedSize) {
    throw new Error(
      `ZIP member ${entry.fileName} expanded ${total} bytes, expected ${expectedSize}`,
    );
  }
  return output;
}

function zipCompressedData(data: Uint8Array, entry: ZipEntry): Uint8Array {
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  const localOffset = entry.localHeaderOffset;
  if (
    localOffset < 0 ||
    localOffset > data.byteLength - LOCAL_HEADER_FIXED_SIZE ||
    view.getUint32(localOffset, true) !== LOCAL_FILE_HEADER_SIGNATURE
  ) {
    throw new Error(
      `Invalid local file header signature at offset ${localOffset}`,
    );
  }
  const localMethod = view.getUint16(localOffset + 8, true);
  const localFileNameLength = view.getUint16(localOffset + 26, true);
  const localExtraLength = view.getUint16(localOffset + 28, true);
  const nameStart = localOffset + LOCAL_HEADER_FIXED_SIZE;
  const dataStart = nameStart + localFileNameLength + localExtraLength;
  const dataEnd = dataStart + entry.compressedSize;
  if (
    localMethod !== entry.compressionMethod ||
    dataStart < nameStart ||
    dataEnd < dataStart ||
    dataEnd > data.byteLength ||
    !bytesEqual(
      data.subarray(nameStart, nameStart + localFileNameLength),
      entry.fileNameBytes,
    )
  ) {
    throw new Error(`ZIP member ${entry.fileName} has inconsistent local metadata`);
  }
  return data.subarray(dataStart, dataEnd);
}

/**
 * Fetch the zip central directory from a URL using HTTP range requests.
 *
 * Strategy:
 * 1. HEAD request to get Content-Length and check range support
 * 2. Fetch the last ~64KiB to find the EOCD and determine CD location
 * 3. If the CD is fully within the tail, parse it directly
 * 4. Otherwise, fetch just the CD range
 * 5. Parse the whole archive if the server or a relay answers a ranged read
 *    with the complete entity. That body starts at offset 0; it is never
 *    treated as the requested tail.
 */
export async function fetchZipCentralDirectory(
  url: string,
): Promise<{ entries: ZipEntry[]; totalSize: number }> {
  // Step 1: HEAD to determine size and range support
  const headResp = await fetch(url, { method: "HEAD" });
  if (!headResp.ok) {
    throw new Error(`HEAD request failed: ${headResp.status} ${headResp.statusText}`);
  }

  const contentLength = parseInt(headResp.headers.get("content-length") || "0", 10);
  const acceptRanges = headResp.headers.get("accept-ranges");

  if (!contentLength || acceptRanges !== "bytes") {
    // Fallback: full download
    const resp = await fetch(url);
    if (!resp.ok) {
      throw new Error(`Fetch failed: ${resp.status} ${resp.statusText}`);
    }
    return parseWholeArchive(resp);
  }

  // The tail and directory are separate reads, so the archive could change
  // between them. With a strong ETag, each ranged answer must carry the same
  // one, or the read fails instead of mixing two versions. (If-Range would
  // do this in one request, but the browser CORS proxy cannot carry it.)
  // Without one, only a change in total length is caught.
  const etag = headResp.headers.get("etag");
  const entityTag = etag !== null && isStrongEntityTag(etag) ? etag : undefined;

  // Step 2: Fetch tail to find EOCD
  const tailSize = Math.min(contentLength, EOCD_MAX_SEARCH);
  const tailStart = contentLength - tailSize;
  const tail = await fetchByteRange(
    url,
    { start: tailStart, end: contentLength - 1 },
    { entityTag },
  );
  if (tail.kind === "whole-entity") return parseWholeArchive(tail.response);
  if (tail.kind === "failed") {
    throw new Error(`ZIP tail read failed: ${tail.reason}`);
  }
  assertSameArchiveLength(tail.completeLength, contentLength);
  const tailData = await tail.bytes();
  const tailView = new DataView(
    tailData.buffer,
    tailData.byteOffset,
    tailData.byteLength,
  );

  // Find EOCD within the tail
  const eocdOffsetInTail = findEOCD(tailData);
  const cdSize = tailView.getUint32(eocdOffsetInTail + 12, true);
  const cdOffset = tailView.getUint32(eocdOffsetInTail + 16, true);

  // Step 3: Check if the CD is fully within the fetched tail
  if (cdOffset >= tailStart) {
    // The central directory is within our tail bytes
    // We need to reconstruct a buffer where the offsets align
    const fullSize = contentLength;
    const buf = new Uint8Array(fullSize);
    buf.set(tailData, tailStart);
    return { entries: parseZipCentralDirectory(buf), totalSize: fullSize };
  }

  // Step 4: Fetch just the central directory range
  const cdEnd = cdOffset + cdSize - 1;
  const cd = await fetchByteRange(
    url,
    { start: cdOffset, end: cdEnd },
    { entityTag },
  );
  if (cd.kind === "whole-entity") return parseWholeArchive(cd.response);
  if (cd.kind === "failed") {
    throw new Error(`ZIP central directory read failed: ${cd.reason}`);
  }
  assertSameArchiveLength(cd.completeLength, contentLength);
  const cdData = await cd.bytes();

  // Build a buffer with CD data at the correct offset and EOCD at the end
  const fullSize = contentLength;
  const buf = new Uint8Array(fullSize);
  buf.set(cdData, cdOffset);
  buf.set(tailData, tailStart);
  return { entries: parseZipCentralDirectory(buf), totalSize: fullSize };
}

async function parseWholeArchive(
  response: Response,
): Promise<{ entries: ZipEntry[]; totalSize: number }> {
  const data = new Uint8Array(await response.arrayBuffer());
  return { entries: parseZipCentralDirectory(data), totalSize: data.length };
}

function assertSameArchiveLength(
  completeLength: number | undefined,
  contentLength: number,
): void {
  if (completeLength !== undefined && completeLength !== contentLength) {
    throw new Error(
      `ZIP archive length changed from ${contentLength} to ${completeLength} between requests`,
    );
  }
}
