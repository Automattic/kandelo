import { mkdtempSync, readFileSync, renameSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import type { HostFileOffset } from "../src/types";
import { HostFileSystem } from "../src/vfs/host-fs";
import type { FileSystemBackend } from "../src/vfs/types";
import { VirtualPlatformIO } from "../src/vfs/vfs";

const TWO_TO_53 = 1n << 53n;
const MIN_I64 = -(1n << 63n);
const MAX_I64 = (1n << 63n) - 1n;
const O_WRONLY = 0o1;
const O_RDWR = 0o2;

const tempRoots: string[] = [];

afterEach(() => {
  while (tempRoots.length > 0) {
    rmSync(tempRoots.pop()!, { recursive: true, force: true });
  }
});

describe("HostFileOffset VFS contract", () => {
  it("forwards exact positions without narrowing", () => {
    const reads: HostFileOffset[] = [];
    const writes: HostFileOffset[] = [];
    const backend = {
      open: () => 7,
      close: () => 0,
      read: (
        _handle: number,
        _buffer: Uint8Array,
        offset: HostFileOffset,
      ) => {
        reads.push(offset);
        return 0;
      },
      write: (
        _handle: number,
        _buffer: Uint8Array,
        offset: HostFileOffset,
      ) => {
        writes.push(offset);
        return 0;
      },
      statfs: () => ({
        type: 0,
        bsize: 4096,
        blocks: 1,
        bfree: 0,
        bavail: 0,
        files: 1,
        ffree: 0,
        fsid: 0,
        namelen: 255,
        frsize: 4096,
        flags: 0,
      }),
    } as unknown as FileSystemBackend;
    const io = new VirtualPlatformIO(
      [{ mountPoint: "/", backend }],
      {
        clockGettime: () => ({ sec: 0, nsec: 0 }),
      },
    );
    const handle = io.open("/file", O_RDWR, 0);
    const byte = new Uint8Array(1);

    expect(io.read(handle, byte, TWO_TO_53 + 1n, 1)).toBe(0);
    expect(io.write(handle, byte, MAX_I64, 1)).toBe(0);
    expect(reads).toEqual([TWO_TO_53 + 1n]);
    expect(writes).toEqual([MAX_I64]);
  });
});

describe("HostFileSystem positions", () => {
  const openFile = (flags: number) => {
    const root = mkdtempSync(join(tmpdir(), "kandelo-host-fs-offset-"));
    tempRoots.push(root);
    const nativePath = join(root, "file");
    writeFileSync(nativePath, "abcdef");
    const io = new HostFileSystem(root);
    return { io, nativePath, handle: io.open("/file", flags, 0) };
  };

  it("reads exactly at and above 2^53", () => {
    const { io, handle } = openFile(O_RDWR);
    expect(io.read(handle, new Uint8Array(1), TWO_TO_53 + 1n, 1)).toBe(0);
    expect(io.read(handle, new Uint8Array(0), MAX_I64, 0)).toBe(0);
    expect(() => io.read(handle, new Uint8Array(1), MAX_I64, 1)).toThrow(/EOVERFLOW/);
    io.close(handle);
  });

  it("fails before a bigint position could be silently lost by writeSync", () => {
    const { io, handle, nativePath } = openFile(O_RDWR);
    expect(() => io.write(handle, new Uint8Array([0x7a]), TWO_TO_53, 1)).toThrow(/EOVERFLOW/);
    expect(readFileSync(nativePath, "utf8")).toBe("abcdef");
    expect(io.write(handle, new Uint8Array([0x5a]), 1n, 1)).toBe(1);
    expect(readFileSync(nativePath, "utf8")).toBe("aZcdef");
    io.close(handle);
  });

  it("refuses negative and out-of-i64 positions", () => {
    const { io, handle } = openFile(O_RDWR);
    expect(() => io.read(handle, new Uint8Array(1), MIN_I64, 1)).toThrow(/EINVAL/);
    expect(() => io.read(handle, new Uint8Array(1), MAX_I64 + 1n, 1)).toThrow(/EOVERFLOW/);
    expect(() => io.write(handle, new Uint8Array(1), MIN_I64 - 1n, 1)).toThrow(/EOVERFLOW/);
    io.close(handle);
  });

  it("keeps an open file through rename, fchmod and unlink", () => {
    const { io, handle, nativePath } = openFile(O_WRONLY);
    const renamed = `${nativePath}.renamed`;
    renameSync(nativePath, renamed);
    writeFileSync(nativePath, "replacement");
    io.fchmod(handle, 0o640);
    expect(io.fstat(handle).mode & 0o777).toBe(0o640);
    expect(io.write(handle, new Uint8Array([0x58]), 2, 1)).toBe(1);
    expect(readFileSync(renamed, "utf8")).toBe("abXdef");
    expect(readFileSync(nativePath, "utf8")).toBe("replacement");
    unlinkSync(renamed);
    expect(io.write(handle, new Uint8Array([0x58]), 6, 1)).toBe(1);
    expect(io.fstat(handle).size).toBe(7);
    io.close(handle);
  });
});
