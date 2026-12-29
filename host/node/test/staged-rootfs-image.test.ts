import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { NodeImageReader } from "../src/vfs/node-image-reader";
import {
  materializeTemporaryImage,
  memoryImageStorage,
  reportImageHashing,
  reportImageWrites,
  type StagedRootfsImageProgress,
  type StagedRootfsImageStorage,
  type TemporaryImageStorage,
} from "../../src/vfs/staged-rootfs-image";

const CHUNK_BYTES = 1024 * 1024;

describe("staged rootfs images", () => {
  it("keeps Node reads bounded and uncached", () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-node-raw-image-"));
    const path = join(directory, "image");
    const bytes = new Uint8Array(2 * CHUNK_BYTES);
    bytes[19] = 1;
    writeFileSync(path, bytes);
    try {
      const reader = NodeImageReader.open(path);
      try {
        const destination = new Uint8Array(128 * 1024);
        expect(reader.readAt(0, destination)).toBe(64 * 1024);
        expect(destination[19]).toBe(1);
        bytes[19] = 2;
        writeFileSync(path, bytes);
        expect(reader.readAt(0, destination)).toBe(64 * 1024);
        expect(destination[19]).toBe(2);
      } finally { reader.close(); }
    } finally { rmSync(directory, { recursive: true, force: true }); }
  });

  it("opens only regular positioned files and closes its reader", () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-node-image-reader-"));
    const path = join(directory, "image.vfs");
    const link = join(directory, "link.vfs");
    try {
      writeFileSync(path, Uint8Array.of(1, 2, 3));
      symlinkSync(path, link);
      expect(() => NodeImageReader.open(link)).toThrow();
      expect(() => NodeImageReader.open(directory)).toThrow();
      const reader = NodeImageReader.open(path);
      const bytes = new Uint8Array(4);
      expect(reader.readAt(1, bytes)).toBe(2);
      expect(bytes.subarray(0, 2)).toEqual(Uint8Array.of(2, 3));
      expect(reader.readAt(-1, bytes)).toBe(-22);
      reader.close();
      expect(reader.readAt(0, bytes)).toBe(-5);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it("reports writes seldom enough to post each report", () => {
    const progress: StagedRootfsImageProgress[] = [];
    const file = memoryImageStorage();
    const storage = reportImageWrites(staging(file), event => progress.push(event));
    const chunk = new Uint8Array(64 * 1024).fill(1);
    const length = 129 * CHUNK_BYTES;
    for (let offset = 0; offset < length; offset += chunk.length) storage.writeAllAt(offset, chunk);
    storage.flush();
    expect(progress[0]).toEqual({ phase: "writing", completed: 0 });
    expect(progress.length).toBeLessThan(40);
    expect(progress.at(-1)).toEqual({ phase: "flushing", completed: 0 });
    const hashing = reportImageHashing(staging(file), event => progress.push(event));
    for (let offset = 0; offset < length; offset += chunk.length) hashing.readExactAt(offset, chunk);
    expect(progress.length).toBeLessThan(150);
    expect(progress.at(-1)).toEqual({ phase: "hashing", completed: length, total: length });
  });

  it("returns an image written out of order", async () => {
    const image = new Uint8Array(CHUNK_BYTES * 2 + 19);
    image.set([7, 8, 9], CHUNK_BYTES * 2);
    image.fill(5, 10, 200_000);
    const bytes = await materializeTemporaryImage(memoryImageStorage(), storage => {
      storage.writeAllAt(CHUNK_BYTES * 2, image.subarray(CHUNK_BYTES * 2, CHUNK_BYTES * 2 + 3));
      storage.writeAllAt(0, image.subarray(0, 200_000));
      storage.setSize(image.length);
      return storage.getSize();
    });
    expect(Buffer.compare(bytes, image)).toBe(0);
  });
});

function staging(file: TemporaryImageStorage): StagedRootfsImageStorage {
  return {
    writeAllAt: (offset, bytes) => { file.writeAt(offset, bytes); },
    readExactAt: (offset, bytes) => { file.readAt(offset, bytes); },
    setSize: length => file.setSize(length),
    flush: () => file.flush(),
    getSize: () => file.getSize(),
  };
}
