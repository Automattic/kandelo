/**
 * The kernel's imports for files outside of it: files and directories of the
 * host below a mount, and programs that the computer's owner gave as bytes.
 */
import { directoryImports, nameReader, statWriter } from "../program/directory-imports";
import { encodeName } from "../program/file-name";
import {
  ERRNO, COMPUTER_REQUEST_WIRE, ST_RDONLY, STATFS_FLAGS, STRUCT_SIZE_WASM_DIRENT,
  WASM_DIRENT_INO_OFFSET, WASM_DIRENT_NAME_LENGTH_OFFSET, WASM_DIRENT_TYPE_OFFSET,
} from "../generated/abi";
import { encodeWasmStatfs, negErrno } from "../program/host-file-records";
import type { KernelPointer, LentMemory } from "./lent-memory";
import type { HostFiles } from "../shared/types";

const { EBADF, EFAULT, EINVAL, EIO, ENOMEM, EOVERFLOW, ERANGE, ESPIPE } = ERRNO;

/** `{lo, hi}` as a signed 64-bit position. */
function position(low: number, high: number): bigint {
  return (BigInt(high | 0) << 32n) | BigInt(low >>> 0);
}

export class HostFileImports {
  /**
   * Programs without a file, by the handle under which the kernel reads them.
   *
   * WHY a handle and not a copy: such a program has no name anywhere, yet the
   * kernel must keep what a process runs (`/proc/self/exe`, the program's fork
   * sections). A copy would cost a whole program in a memory that never
   * shrinks. The bytes here are the ones that this Worker already has. The
   * kernel closes the handle when nothing refers to the program any more.
   */
  readonly #programs = new Map<number, Uint8Array>();
  /** Far above any handle of a `HostFiles`, and the kernel takes no other for a
   * program. */
  #nextProgram = Number(COMPUTER_REQUEST_WIRE.runProgram.firstImageHandle);
  /**
   * The entry that a directory gave last, until the kernel has it. The
   * directory has gone on to the next by then.
   */
  readonly #entries = new Map<number, { name: string; type: number; ino: number | bigint }>();
  readonly #print: (stream: 1 | 2, bytes: Uint8Array) => void;

  /** `print` gets what the kernel writes to the host's own output. */
  constructor(print: (stream: 1 | 2, bytes: Uint8Array) => void) {
    this.#print = print;
  }

  /** Hold `bytes`, which must not change, and return their handle. */
  addProgram(bytes: Uint8Array): bigint {
    this.#programs.set(this.#nextProgram, bytes);
    return BigInt(this.#nextProgram++);
  }

  /** Forget a program that the kernel did not take. */
  dropProgram(handle: bigint): void { this.#programs.delete(Number(handle)); }

  get programCount(): number { return this.#programs.size; }

  imports(kernel: LentMemory, files: HostFiles) {
    const withName = nameReader(kernel), writeStat = statWriter(kernel);
    const attempt = (run: () => number): number => {
      try { return run(); } catch (error) { return negErrno(error); }
    };
    const writeStatfs = (to: KernelPointer, statfs: Parameters<typeof encodeWasmStatfs>[0]): number =>
      kernel.write(to, encodeWasmStatfs(statfs)) ? 0 : -EFAULT;
    /** What a backend says it wrote of `length` bytes, or EIO. */
    const written = (count: number, length: number): number =>
      Number.isSafeInteger(count) && count >= 0 && count <= length ? count : -EIO;

    return {
      ...directoryImports(kernel, files),
      host_openat: (dir: bigint, name: KernelPointer, nameLength: number, flags: number, mode: number): bigint =>
        BigInt(withName(name, nameLength, (entry) => files.openat(Number(dir), entry, flags, mode))),
      host_close: (handle: bigint): number => {
        const number = Number(handle);
        if (this.#programs.delete(number)) return 0;
        // The host's own streams stay open. Node can hang while it closes one.
        if (number >= 0 && number <= 2) return 0;
        // A handle can come again after this, also if the close fails.
        this.#entries.delete(number);
        return attempt(() => files.close(number));
      },

      /** Without a position there is only the input of a process that the host
       * gave none, which has ended. The kernel has the position of each file. */
      host_read: (handle: bigint, to: KernelPointer, length: number): number => {
        if (!kernel.holds(to, length)) return -EFAULT;
        return this.#programs.has(Number(handle)) ? -ESPIPE : handle === 0n ? 0 : -EBADF;
      },
      host_pread: (handle: bigint, to: KernelPointer, length: number, low: number, high: number): number =>
        attempt(() => {
          if (!kernel.holds(to, length)) return -EFAULT;
          const at = position(low, high);
          const program = this.#programs.get(Number(handle));
          if (program !== undefined) {
            if (at < 0n || at > BigInt(Number.MAX_SAFE_INTEGER)) return -EINVAL;
            const bytes = program.subarray(Number(at), Number(at) + length);
            return kernel.write(to, bytes) ? bytes.byteLength : -EFAULT;
          }
          let bytes: Uint8Array;
          // One operation can be larger than what the host still has.
          try { bytes = new Uint8Array(length); } catch { return -ENOMEM; }
          const count = written(files.read(Number(handle), bytes, at, length), length);
          return count < 0 || kernel.write(to, bytes.subarray(0, count)) ? count : -EFAULT;
        }),

      /** The same: only the host's own output has no position. */
      host_write: (handle: bigint, from: KernelPointer, length: number): number => {
        const bytes = kernel.read(from, length);
        if (bytes === undefined) return -EFAULT;
        if (handle !== 1n && handle !== 2n) return -EBADF;
        this.#print(handle === 1n ? 1 : 2, bytes);
        return length;
      },
      host_append: (handle: bigint, from: KernelPointer, length: number): number => attempt(() => {
        const bytes = kernel.read(from, length);
        return bytes === undefined ? -EFAULT : written(files.append(Number(handle), bytes, length), length);
      }),
      host_pwrite: (handle: bigint, from: KernelPointer, length: number, low: number, high: number): number =>
        attempt(() => {
          const bytes = kernel.read(from, length);
          return bytes === undefined ? -EFAULT
            : written(files.write(Number(handle), bytes, position(low, high), length), length);
        }),

      host_fstat: (handle: bigint, stat: KernelPointer): number => attempt(() => {
        const program = this.#programs.get(Number(handle));
        // No name anywhere (`nlink` 0), and nothing by which to share it (`ino` 0).
        return writeStat(stat, program === undefined ? files.fstat(Number(handle)) : {
          dev: 0, ino: 0, mode: 0o100555, nlink: 0, uid: 0, gid: 0,
          size: program.byteLength, atimeMs: 0, mtimeMs: 0, ctimeMs: 0,
        });
      }),
      host_fstatfs: (handle: bigint, statfs: KernelPointer): number => attempt(() => {
        const program = this.#programs.get(Number(handle));
        return writeStatfs(statfs, program === undefined ? files.fstatfs(Number(handle)) : {
          type: 0x4b505247, bsize: 4096, blocks: Math.ceil(program.byteLength / 4096),
          bfree: 0, bavail: 0, files: 1, ffree: 0, fsid: 0,
          namelen: 0, frsize: 4096, flags: ST_RDONLY | STATFS_FLAGS.ST_NOSUID,
        });
      }),
      host_fpathconf: (handle: bigint, name: number, value: KernelPointer): number => attempt(() => {
        const found = BigInt64Array.of(BigInt(files.fpathconf(Number(handle), name) ?? -1));
        return kernel.write(value, new Uint8Array(found.buffer)) ? 0 : -EFAULT;
      }),
      host_ftruncate: (handle: bigint, length: bigint): number => {
        if (length < 0n) return -EINVAL;
        if (length > BigInt(Number.MAX_SAFE_INTEGER)) return -EOVERFLOW;
        return attempt(() => (files.ftruncate(Number(handle), Number(length)), 0));
      },
      host_fsync: (handle: bigint): number => attempt(() => (files.fsync(Number(handle)), 0)),
      /** 0 if the native file system recorded the time of the change, else 1. */
      host_fchmod: (handle: bigint, mode: number): number =>
        attempt(() => files.fchmod(Number(handle), mode) ? 0 : 1),
      host_futimens: (
        handle: bigint, atimeSec: bigint, atimeNsec: bigint, mtimeSec: bigint, mtimeNsec: bigint,
      ): number => attempt(() => (files.futimens(
        Number(handle), Number(atimeSec), Number(atimeNsec), Number(mtimeSec), Number(mtimeNsec)), 0)),

      /** The next entry: 1 if there was one, 0 at the end. */
      host_readdir: (handle: bigint, dirent: KernelPointer, name: KernelPointer, nameLength: number): number =>
        attempt(() => {
          const number = Number(handle);
          if (!kernel.holds(dirent, STRUCT_SIZE_WASM_DIRENT) || !kernel.holds(name, nameLength)) return -EFAULT;
          let entry = this.#entries.get(number);
          if (entry === undefined) {
            const next = files.readdir(number);
            if (next === null) return 0;
            this.#entries.set(number, entry = next);
          }
          const encoded = encodeName(entry.name);
          // The kernel can ask again with more room.
          if (encoded.length > nameLength) return -ERANGE;
          const record = new DataView(new ArrayBuffer(STRUCT_SIZE_WASM_DIRENT));
          record.setBigUint64(WASM_DIRENT_INO_OFFSET, BigInt(entry.ino), true);
          record.setUint32(WASM_DIRENT_TYPE_OFFSET, entry.type, true);
          record.setUint32(WASM_DIRENT_NAME_LENGTH_OFFSET, encoded.length, true);
          if (!kernel.write(dirent, new Uint8Array(record.buffer)) || !kernel.write(name, encoded)) return -EFAULT;
          this.#entries.delete(number);
          return 1;
        }),
    };
  }
}
