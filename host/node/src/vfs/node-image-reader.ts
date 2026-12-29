import { closeSync, constants, fstatSync, openSync, readSync } from "node:fs";
import { isAbsolute } from "node:path";
import { MAX_IMAGE_READ_BYTES } from "../../../src/vfs/image-integrity";

/** An image file the kernel reads, checks and caches. */
export class NodeImageReader {
  private closed = false;

  private constructor(private readonly fd: number, readonly length: number) {}

  static open(path: string): NodeImageReader {
    if (!isAbsolute(path)) throw new Error("rootfs image file path must be absolute");
    if (constants.O_NOFOLLOW === undefined) {
      throw new Error("rootfs image file requires no-follow opens");
    }
    const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
    try {
      const metadata = fstatSync(fd, { bigint: true });
      const length = Number(metadata.size);
      if (!metadata.isFile() || !Number.isSafeInteger(length) || length <= 0) {
        throw new Error("rootfs image file must be a nonempty regular file with a safe length");
      }
      return new NodeImageReader(fd, length);
    } catch (error) {
      closeSync(fd);
      throw error;
    }
  }

  readAt(offset: number, destination: Uint8Array): number {
    if (!Number.isSafeInteger(offset) || offset < 0) return -22;
    if (offset >= this.length) return 0;
    if (this.closed) return -5;
    try {
      const limit = Math.min(destination.byteLength, MAX_IMAGE_READ_BYTES, this.length - offset);
      return readSync(this.fd, destination, 0, limit, offset);
    } catch {
      return -5;
    }
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    closeSync(this.fd);
  }
}
